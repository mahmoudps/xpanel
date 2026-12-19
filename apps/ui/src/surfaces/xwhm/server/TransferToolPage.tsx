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
import { apiDelete, apiGet, apiPatch, apiPost, apiPut } from '../../../lib/api-client.ts'
import { useLiveResource } from '../../../lib/live-resource.ts'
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
import { stateLabel } from '../../../lib/state-labels.ts'

interface CpanelImportRecord {
  readonly id: string
  readonly origin: 'upload' | 'ssh'
  readonly filename: string
  readonly source: string | null
  readonly state: 'uploading' | 'queued' | 'fetching' | 'inspecting' | 'review' | 'importing' | 'imported' | 'syncing' | 'failed'
  readonly targetUsername: string | null
  readonly lastSync?: { readonly at: string } | null
  readonly syncError?: string | null
  readonly bytes: number | null
  readonly sha256: string | null
  readonly conflicts: readonly { readonly kind: 'username' | 'domain'; readonly value: string }[]
  readonly unmapped: readonly { readonly tag: string; readonly code: string; readonly message: string }[]
  readonly error: string | null
  readonly plan?: { readonly format?: string } | null
  readonly revision: string
  readonly createdAt: string
}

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

interface CpanelSourceAccount {
  readonly user: string
  readonly domain: string
  readonly plan: string
  readonly diskBytes: number | null
  readonly suspended: boolean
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
    case 'skipped': return bi(locale, 'skipped', 'لم يُنقل')
    default: return tag
  }
}

export default function TransferToolPage(props: WorkspacePageProps) {
  const { locale, t, pageTitle, breadcrumbs, capabilityState } = usePageIdentity(props)
  const { pushToast } = useToast()

  const { data, loading, error: loadError, reload: loadAll } = useLiveResource(async (signal) => {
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
  const [sshUser, setSshUser] = useState('')
  const [sshFingerprint, setSshFingerprint] = useState('')
  const [sshHostKeys, setSshHostKeys] = useState<readonly { readonly type: string; readonly fingerprint: string }[] | null>(null)
  const [sshAccounts, setSshAccounts] = useState<readonly CpanelSourceAccount[] | null>(null)
  const [sshPackages, setSshPackages] = useState<readonly CpanelSourcePackage[] | null>(null)
  const [sshSettings, setSshSettings] = useState<CpanelSettingsReview | null>(null)
  const [transferKey, setTransferKey] = useState<{ readonly publicKey: string; readonly fingerprint: string } | null>(null)
  const [selectedImportId, setSelectedImportId] = useState('')
  const [planChoice, setSelectedPlanId] = useState('')
  const selectedPlanId = planChoice || plans[0]?.id || ''
  // The plan the archive names, made here from its limits when no plan has that name.
  const planBody = () => selectedPlanId === SOURCE_PLAN ? { planFromSource: true } : { planId: selectedPlanId }
  const [importProgress, setImportProgress] = useState<{ status: 'running' | 'succeeded' | 'failed'; message: string; percent?: number } | null>(null)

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
    () => workspace?.cpanelImports.find(item => item.id === selectedImportId) ?? workspace?.cpanelImports[0] ?? null,
    [workspace, selectedImportId],
  )

  const handleUploadArchive = async () => {
    if (!archiveFile) return
    setSubmitting(true)
    setImportProgress({ status: 'running', message: bi(locale, 'Starting archive upload...', 'بدء رفع الأرشيف...'), percent: 5 })
    try {
      const init = await apiPost<{ cpanelImport: CpanelImportRecord; chunkBytes: number }>(
        '/api/transfers/cpanel-imports',
        {
          filename: archiveFile.name,
          bytes: archiveFile.size,
          ...(cpanelTargetUser.trim() ? { targetUsername: cpanelTargetUser.trim() } : {}),
        },
      )
      const chunkBytes = Math.max(1024 * 256, init.chunkBytes)
      let offset = 0
      let latest = init.cpanelImport
      while (offset < archiveFile.size) {
        const slice = archiveFile.slice(offset, Math.min(archiveFile.size, offset + chunkBytes))
        const data = await readFileAsBase64Chunk(slice)
        const res = await apiPut<{ received: number; cpanelImport?: CpanelImportRecord }>(
          `/api/transfers/cpanel-imports/${init.cpanelImport.id}`,
          { offset, data },
        )
        offset = res.received
        if (res.cpanelImport) latest = res.cpanelImport
        const pct = Math.min(95, Math.round((offset / archiveFile.size) * 90))
        setImportProgress({ status: 'running', message: bi(locale, `Uploaded ${formatBytes(offset, locale)}`, `تم رفع ${formatBytes(offset, locale)}`), percent: pct })
      }
      setSelectedImportId(latest.id)
      setImportProgress({ status: 'succeeded', message: bi(locale, 'Archive uploaded and queued for inspection', 'تم رفع الأرشيف وجارٍ فحصه'), percent: 100 })
      pushToast({ title: bi(locale, 'Archive uploaded', 'تم رفع الأرشيف'), tone: 'ok' })
      await loadAll()
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      setImportProgress({ status: 'failed', message: info.message })
      pushToast({ title: t('states.errorDefaultTitle'), description: info.message, tone: 'bad' })
    } finally {
      setSubmitting(false)
    }
  }

  // Trust on first use: the source's host keys are shown, and root confirms one before any fetch.
  const handleSshScan = async () => {
    setSubmitting(true)
    try {
      const res = await apiPost<{ hostKeys: readonly { type: string; fingerprint: string }[] }>('/api/transfers/cpanel-imports/ssh', {
        host: sshHost.trim(),
        port: Number(sshPort) || 22,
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
    port: Number(sshPort) || 22,
    hostKeyFingerprint: sshFingerprint.trim(),
  })

  const handleSshAccounts = async () => {
    setSubmitting(true)
    try {
      const res = await apiPost<{ accounts: readonly CpanelSourceAccount[] }>('/api/transfers/cpanel-imports/ssh/accounts', sshSource())
      setSshAccounts(res.accounts)
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      pushToast({ title: t('states.errorDefaultTitle'), description: info.message, tone: 'bad' })
    } finally {
      setSubmitting(false)
    }
  }

  const handleSshPackages = async () => {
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
    if (!sshSettings) return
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

  // One account keeps an optional new name; a list is fetched one after another, names unchanged.
  const handleSshFetch = async (users?: readonly string[]) => {
    setSubmitting(true)
    try {
      const res = await apiPost<{ cpanelImports: readonly CpanelImportRecord[] }>('/api/transfers/cpanel-imports/ssh', {
        ...sshSource(),
        ...(users
          ? { cpanelUsers: users }
          : { cpanelUser: sshUser.trim(), ...(cpanelTargetUser.trim() ? { targetUsername: cpanelTargetUser.trim() } : {}) }),
      })
      setSelectedImportId(res.cpanelImports[0]?.id ?? '')
      pushToast({
        title: res.cpanelImports.length > 1
          ? bi(locale, `Fetching ${res.cpanelImports.length} accounts one after another`, `جارٍ جلب ${formatCount(res.cpanelImports.length, locale)} حساب واحداً تلو الآخر`)
          : bi(locale, 'SSH archive fetch started', 'بدأ جلب الأرشيف عبر SSH'),
        tone: 'ok',
      })
      await loadAll()
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      pushToast({ title: t('states.errorDefaultTitle'), description: info.message, tone: 'bad' })
    } finally {
      setSubmitting(false)
    }
  }

  const handleExecuteImport = async () => {
    if (!activeImport || !selectedPlanId) return
    setSubmitting(true)
    setImportProgress({ status: 'running', message: bi(locale, 'Importing account...', 'جارٍ استيراد الحساب...'), percent: 50 })
    try {
      await apiPatch(`/api/transfers/cpanel-imports/${activeImport.id}`, {
        expectedRevision: activeImport.revision,
        action: 'import',
        ...planBody(),
      })
      setImportProgress({ status: 'succeeded', message: bi(locale, 'Import queued', 'تم إدراج الاستيراد في قائمة الانتظار'), percent: 100 })
      pushToast({ title: bi(locale, 'Import started', 'بدأ الاستيراد'), tone: 'ok' })
      await loadAll()
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      setImportProgress({ status: 'failed', message: info.message })
      pushToast({ title: t('states.errorDefaultTitle'), description: info.message, tone: info.unknownOutcome ? 'warn' : 'bad' })
    } finally {
      setSubmitting(false)
    }
  }

  // Each ready archive is imported on its own with the chosen plan; one refusal does not stop the rest.
  const readyImports = (workspace?.cpanelImports ?? []).filter(i => i.state === 'review' && i.conflicts.length === 0)
  const handleImportAllReady = async () => {
    if (!selectedPlanId || readyImports.length === 0) return
    setSubmitting(true)
    let started = 0
    const refused: string[] = []
    for (const item of readyImports) {
      try {
        await apiPatch(`/api/transfers/cpanel-imports/${item.id}`, { expectedRevision: item.revision, action: 'import', ...planBody() })
        started += 1
      } catch (err) {
        refused.push(`${item.filename}: ${extractErrorInfo(err, locale).message}`)
      }
    }
    pushToast({
      title: bi(locale, `Imports started: ${started}`, `الاستيرادات التي بدأت: ${formatCount(started, locale)}`),
      description: refused.length ? refused.join('; ') : undefined,
      tone: refused.length ? 'warn' : 'ok',
    })
    setSubmitting(false)
    await loadAll()
  }

  const handleSyncImport = async (item: CpanelImportRecord) => {
    try {
      await apiPatch(`/api/transfers/cpanel-imports/${item.id}`, {
        expectedRevision: item.revision,
        action: 'sync',
      })
      pushToast({
        title: bi(locale, 'Sync started', 'بدأت المزامنة'),
        description: bi(
          locale,
          'Files changed on the source since the last copy and every database are copied over the site here.',
          'تُنسخ الملفات التي تغيّرت على المصدر منذ آخر نسخ، وكل قواعد البيانات، فوق الموقع هنا.',
        ),
        tone: 'info',
      })
      await loadAll()
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      pushToast({ title: t('states.errorDefaultTitle'), description: info.message, tone: 'bad' })
    }
  }

  const handleDiscardImport = async (item: CpanelImportRecord) => {
    try {
      await apiPatch(`/api/transfers/cpanel-imports/${item.id}`, {
        expectedRevision: item.revision,
        action: 'discard',
      })
      pushToast({ title: bi(locale, 'Import discarded', 'تم تجاهل الاستيراد'), tone: 'ok' })
      await loadAll()
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      pushToast({ title: t('states.errorDefaultTitle'), description: info.message, tone: 'bad' })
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

  const sshAccountColumns: DataTableColumn<CpanelSourceAccount>[] = [
    {
      id: 'user',
      header: bi(locale, 'Account', 'الحساب'),
      cell: a => (
        <div>
          <div className="font-mono font-medium"><Bdi>{a.user}</Bdi></div>
          <div className="text-[12px] text-muted font-mono"><Bdi>{a.domain}</Bdi></div>
        </div>
      ),
      sortValue: a => a.user,
      mobileRole: 'primary',
    },
    {
      id: 'plan',
      header: bi(locale, 'Plan', 'الخطة'),
      cell: a => (
        <div className="space-y-1">
          <Bdi className="font-mono">{a.plan}</Bdi>
          {a.suspended && <StatusBadge tone="warn" label={bi(locale, 'Suspended', 'موقوف')} />}
        </div>
      ),
      mobileRole: 'secondary',
    },
    {
      id: 'disk',
      header: bi(locale, 'Disk', 'المساحة'),
      align: 'end',
      sortValue: a => a.diskBytes ?? -1,
      cell: a => <span className="tabular-nums"><Bdi>{a.diskBytes === null ? '—' : formatBytes(a.diskBytes, locale)}</Bdi></span>,
      mobileRole: 'metric',
    },
  ]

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
        'Upload an account backup from cPanel, DirectAdmin, HestiaCP, Plesk or CyberPanel; the panel is read from the archive. A cPanel account can also be fetched over SSH.',
        'ارفع نسخة احتياطية لحساب من cPanel أو DirectAdmin أو HestiaCP أو Plesk أو CyberPanel؛ تُعرف اللوحة من الأرشيف نفسه. ويمكن أيضًا جلب حساب cPanel عبر SSH.',
      ),
      content: (
        <div className="space-y-6">
          <div className="ds-form">
            <Field label={<IsolatedText text={bi(locale, 'Archive file (.tar, .tar.gz, .tar.zst)', 'ملف الأرشيف (.tar أو .tar.gz أو .tar.zst)')} tokens={['.tar', '.tar.gz', '.tar.zst']} />}>
              {({ id }) => (
                <input
                  id={id}
                  type="file"
                  accept=".tar,.tar.gz,.tgz,.tar.zst,.tzst,application/x-tar,application/gzip,application/zstd"
                  onChange={(e) => setArchiveFile(e.target.files?.[0] ?? null)}
                  className="ds-input"
                />
              )}
            </Field>
            <Field label={bi(locale, 'Destination username (optional override)', 'اسم المستخدم المستهدف (اختياري)')}>
              {({ id }) => (
                <Input id={id} technicalLtr value={cpanelTargetUser} onChange={(e) => setCpanelTargetUser(e.target.value)} placeholder="account1" />
              )}
            </Field>
            <div>
              <Button
                variant="primary"
                leadingIcon={<Upload className="size-4" />}
                loading={submitting}
                disabled={!archiveFile || !workspace?.capabilities.cpanelImport}
                onClick={() => void handleUploadArchive()}
              >
                {bi(locale, 'Upload & inspect archive', 'رفع وفحص الأرشيف')}
              </Button>
            </div>
          </div>

          <div className="border-t border-line pt-4 ds-form">
            <h3 className="text-[15px] font-semibold text-text">
              {bi(locale, 'Or fetch over SSH', 'أو الجلب عبر SSH')}
            </h3>
            <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
              <Field label={bi(locale, 'Remote host', 'المضيف البعيد')}>
                {({ id }) => <Input id={id} technicalLtr value={sshHost} onChange={(e) => setSshHost(e.target.value)} />}
              </Field>
              <Field label={bi(locale, 'SSH port', 'منفذ SSH')}>
                {({ id }) => <Input id={id} type="number" technicalLtr value={sshPort} onChange={(e) => setSshPort(e.target.value)} />}
              </Field>
              <Field label={bi(locale, 'cPanel username', 'اسم مستخدم cPanel')}>
                {({ id }) => <Input id={id} technicalLtr value={sshUser} onChange={(e) => setSshUser(e.target.value)} />}
              </Field>
              <Field label={bi(locale, 'Host key fingerprint', 'بصمة مفتاح المضيف')}>
                {({ id }) => <Input id={id} technicalLtr value={sshFingerprint} onChange={(e) => setSshFingerprint(e.target.value)} placeholder="SHA256:..." />}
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
                        onClick={() => setSshFingerprint(key.fingerprint)}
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
                disabled={!sshHost.trim() || !workspace?.capabilities.cpanelImport}
                onClick={() => void handleSshScan()}
              >
                {bi(locale, 'Scan host keys', 'فحص مفاتيح المضيف')}
              </Button>
              <Button
                variant="secondary"
                loading={submitting}
                disabled={!sshHost.trim() || !sshUser.trim() || !sshFingerprint.trim() || !workspace?.capabilities.cpanelImport}
                onClick={() => void handleSshFetch()}
              >
                {bi(locale, 'Fetch via SSH', 'جلب عبر SSH')}
              </Button>
              <Button
                variant="secondary"
                loading={submitting}
                disabled={!sshHost.trim() || !sshFingerprint.trim() || !workspace?.capabilities.cpanelImport}
                onClick={() => void handleSshAccounts()}
              >
                {bi(locale, 'List the source accounts', 'عرض حسابات المصدر')}
              </Button>
              <Button
                variant="secondary"
                loading={submitting}
                disabled={!sshHost.trim() || !sshFingerprint.trim() || !workspace?.capabilities.cpanelImport}
                onClick={() => void handleSshPackages()}
              >
                {bi(locale, 'List the source packages', 'عرض حزم المصدر')}
              </Button>
              <Button
                variant="secondary"
                loading={submitting}
                disabled={!sshHost.trim() || !sshFingerprint.trim() || !workspace?.capabilities.cpanelImport}
                onClick={() => void handleSshSettings()}
              >
                {bi(locale, 'Review the source server settings', 'مراجعة إعدادات خادم المصدر')}
              </Button>
            </div>
            {sshAccounts && (
              <DataTable
                rows={sshAccounts}
                columns={sshAccountColumns}
                getRowId={a => a.user}
                getRowLabel={a => a.user}
                selectable
                searchable={sshAccounts.length > 10}
                bulkActions={[{
                  id: 'fetch',
                  label: bi(locale, 'Fetch the selected accounts', 'جلب الحسابات المحددة'),
                  onAction: rows => rows.length > 50
                    ? pushToast({ title: bi(locale, 'Choose at most 50 accounts at a time', 'اختر 50 حساباً على الأكثر في كل مرة'), tone: 'warn' })
                    : void handleSshFetch(rows.map(a => a.user)),
                }]}
                emptyTitle={bi(locale, 'The source has no accounts', 'لا توجد حسابات على المصدر')}
                emptyDescription={bi(locale, 'Up to 50 accounts are fetched in one go, one after another.', 'يُجلب حتى 50 حساباً في المرة الواحدة، واحداً تلو الآخر.')}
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
                  label: `${item.filename} (${item.state})`,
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
              <Button variant="secondary" loading={submitting} disabled={submitting || !selectedPlanId} onClick={() => void handleImportAllReady()}>
                {bi(locale, `Import every ready archive (${readyImports.length})`, `استيراد كل الأرشيفات الجاهزة (${formatCount(readyImports.length, locale)})`)}
              </Button>
              <span className="text-sm text-muted">
                {bi(locale, 'Archives with conflicts wait for their own review.', 'تنتظر الأرشيفات ذات التعارضات مراجعتها الخاصة.')}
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
                  <StatusBadge tone={importStateTone(activeImport.state)} label={stateLabel(locale, activeImport.state)} />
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
      validate: () => Boolean(activeImport && activeImport.state === 'review' && selectedPlanId),
      content: (
        <div className="space-y-3 text-[14px] text-text-2">
          <p>
            {bi(locale, 'Selected archive:', 'الأرشيف المحدد:')}{' '}
            <strong className="font-mono text-text"><Bdi>{activeImport?.filename ?? '—'}</Bdi></strong>
          </p>
          <p>
            {bi(locale, 'State:', 'الحالة:')}{' '}
            <StatusBadge tone={activeImport ? importStateTone(activeImport.state) : 'neutral'} label={activeImport?.state ?? '—'} />
          </p>
        </div>
      ),
    },
  ], [locale, archiveFile, cpanelTargetUser, submitting, workspace, sshHost, sshPort, sshUser, sshFingerprint, sshHostKeys, sshAccounts, sshPackages, sshSettings, transferKey, activeImport, plans, selectedPlanId])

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
      cell: row => <StatusBadge tone="neutral" label={row.origin} />,
      mobileRole: 'secondary',
    },
    {
      id: 'state',
      header: t('common.status'),
      cell: row => (
        <div className="space-y-1">
          <StatusBadge tone={importStateTone(row.state)} label={stateLabel(locale, row.state)} />
          {row.syncError ? (
            <p className="text-[12px] text-bad">{row.syncError}</p>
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
          {row.origin === 'ssh' && row.state === 'imported' && (
            <Button
              variant="secondary"
              size="sm"
              leadingIcon={<RefreshCw className="size-4" />}
              onClick={() => void handleSyncImport(row)}
            >
              {bi(locale, 'Sync changes', 'مزامنة التغييرات')}
            </Button>
          )}
          <Button
            variant="ghost"
            size="sm"
            leadingIcon={<Trash2 className="size-4" />}
            disabled={row.state === 'syncing'}
            onClick={() => void handleDiscardImport(row)}
          >
            {row.state === 'queued' ? bi(locale, 'Remove from queue', 'إزالة من الطابور') : t('common.delete')}
          </Button>
        </div>
      ),
    },
  ], [locale, t])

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
                  <Wizard
                    steps={cpanelSteps}
                    dryRunPlan={
                      activeImport
                        ? [
                            `${activeImport.filename} (${activeImport.state})`,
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
                    jobProgress={importProgress}
                    submitting={submitting}
                    submitLabel={bi(locale, 'Start import', 'بدء الاستيراد')}
                    onSubmit={handleExecuteImport}
                  />

                  <DataTable
                    rows={workspace?.cpanelImports ?? []}
                    columns={importColumns}
                    getRowId={r => r.id}
                    getRowLabel={r => r.filename}
                    searchable={false}
                    emptyTitle={bi(locale, 'No cPanel imports yet', 'لا توجد عمليات استيراد بعد')}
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
                    open={removeSession !== null}
                    onOpenChange={(open) => { if (!open) setRemoveSession(null) }}
                    title={bi(locale, 'Remove transfer session', 'حذف جلسة النقل')}
                    description={bi(locale, 'The session and its results are removed. Copied accounts stay on this server.', 'تُحذف الجلسة ونتائجها. تبقى الحسابات المنسوخة على هذا الخادم.')}
                    targetLabel={removeSession?.summary.source || removeSession?.session.id}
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
