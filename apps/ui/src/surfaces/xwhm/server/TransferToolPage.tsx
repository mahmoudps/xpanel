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
import { formatBytes } from '../../../lib/formatters.ts'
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
  type TransferRevertLoss,
  type TransferSessionEntry,
} from './TransferSessionWizard.tsx'
import { stateLabel } from '../../../lib/state-labels.ts'

interface CpanelImportRecord {
  readonly id: string
  readonly origin: 'upload' | 'ssh'
  readonly filename: string
  readonly source: string | null
  readonly state: 'uploading' | 'fetching' | 'inspecting' | 'review' | 'importing' | 'imported' | 'failed'
  readonly targetUsername: string | null
  readonly bytes: number | null
  readonly sha256: string | null
  readonly conflicts: readonly { readonly kind: 'username' | 'domain'; readonly value: string }[]
  readonly unmapped: readonly { readonly tag: string; readonly code: string; readonly message: string }[]
  readonly error: string | null
  readonly revision: string
  readonly createdAt: string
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

// Final states of a run; a session in one of them can be removed.
const TRANSFER_FINAL_STATES = ['completed', 'failed', 'cancelled']

function sessionStateTone(state: string): 'ok' | 'warn' | 'bad' | 'info' | 'neutral' {
  if (state === 'completed') return 'ok'
  if (state === 'failed') return 'bad'
  if (state === 'applying') return 'warn'
  if (state === 'cancelled') return 'neutral'
  return 'info'
}

function importStateTone(state: CpanelImportRecord['state']): 'ok' | 'warn' | 'bad' | 'info' | 'neutral' {
  if (state === 'imported') return 'ok'
  if (state === 'review') return 'info'
  if (state === 'failed') return 'bad'
  if (state === 'uploading' || state === 'fetching' || state === 'inspecting' || state === 'importing') return 'warn'
  return 'neutral'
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
  const [transferKey, setTransferKey] = useState<{ readonly publicKey: string; readonly fingerprint: string } | null>(null)
  const [selectedImportId, setSelectedImportId] = useState('')
  const [planChoice, setSelectedPlanId] = useState('')
  const selectedPlanId = planChoice || plans[0]?.id || ''
  const [importProgress, setImportProgress] = useState<{ status: 'running' | 'succeeded' | 'failed'; message: string; percent?: number } | null>(null)

  // Remote xPanel transfer state
  const [credLabel, setCredLabel] = useState('')
  const [credToken, setCredToken] = useState('')
  const [sourceUrl, setSourceUrl] = useState('')
  const [credChoice, setSourceCredId] = useState('')
  const sourceCredId = credChoice || credentials.items[0]?.id || ''
  const [sourceTlsPin, setSourceTlsPin] = useState('')
  const [liveMove, setLiveMove] = useState(false)
  const [revertPreview, setRevertPreview] = useState<{ readonly sessionId: string; readonly preview: TransferRevertLoss } | null>(null)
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
        cpanelUser: sshUser.trim(),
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

  const handleSshFetch = async () => {
    setSubmitting(true)
    try {
      const res = await apiPost<{ cpanelImport: CpanelImportRecord }>('/api/transfers/cpanel-imports/ssh', {
        host: sshHost.trim(),
        port: Number(sshPort) || 22,
        hostKeyFingerprint: sshFingerprint.trim(),
        cpanelUser: sshUser.trim(),
        ...(cpanelTargetUser.trim() ? { targetUsername: cpanelTargetUser.trim() } : {}),
      })
      setSelectedImportId(res.cpanelImport.id)
      pushToast({ title: bi(locale, 'SSH archive fetch started', 'بدأ جلب الأرشيف عبر SSH'), tone: 'ok' })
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
        planId: selectedPlanId,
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

  // A revert is confirmed against the preview of what it drops, observed now.
  const handleRevertPreview = async (sessionId: string, account: string) => {
    setSubmitting(true)
    try {
      const res = await apiPatch<{ preview: TransferRevertLoss }>(`/api/transfers/sessions/${sessionId}`, { action: 'revert-preview', account })
      setRevertPreview({ sessionId, preview: res.preview })
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      pushToast({ title: t('states.errorDefaultTitle'), description: info.message, tone: 'bad' })
    } finally {
      setSubmitting(false)
    }
  }

  const describeLoss = (loss: TransferRevertLoss): string => {
    const unknown = bi(locale, 'unknown', 'غير معروف')
    const mail = loss.mail === 'unknown' ? unknown : formatCount(loss.mail.reduce((n, m) => n + m.messages, 0), locale)
    const files = loss.files === 'unknown' ? unknown : formatCount(loss.files, locale)
    const zones = loss.zones === 'unknown' ? unknown : `${formatCount(loss.zones.changed, locale)} / ${formatCount(loss.zones.total, locale)}`
    const edge = loss.edgeNotCarriedBack === 'unknown' ? unknown : loss.edgeNotCarriedBack.join(', ') || '—'
    return bi(
      locale,
      `The source serves the account again with its zones as they were at the cutover, and the copy here is removed. Nothing is carried back. Since the cutover: mail messages ${mail}; other files ${files}; databases on the copy ${formatCount(loss.databases.onCopy, locale)} (changes unknown); zones changed ${zones}; edge settings saved ${edge}.`,
      `يعود المصدر لخدمة الحساب بمناطقه كما كانت عند التحويل، وتُحذف النسخة هنا. لا يُعاد شيء إلى المصدر. منذ التحويل: رسائل البريد ${mail}؛ ملفات أخرى ${files}؛ قواعد البيانات على النسخة ${formatCount(loss.databases.onCopy, locale)} (تغييراتها غير معروفة)؛ مناطق تغيّرت ${zones}؛ إعدادات الحافة المحفوظة ${edge}.`,
    )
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

  const cpanelSteps = useMemo<WizardStep[]>(() => [
    {
      id: 'acquire',
      title: bi(locale, 'Upload or fetch cPanel archive', 'رفع أو جلب أرشيف cPanel'),
      description: (
        <IsolatedText
          text={bi(locale, 'Upload a cpmove-*.tar.gz archive or fetch directly over SSH.', 'ارفع أرشيف cpmove-*.tar.gz أو اجلبه مباشرة عبر SSH.')}
          tokens={['cpmove-*.tar.gz']}
        />
      ),
      content: (
        <div className="space-y-6">
          <div className="ds-form">
            <Field label={<IsolatedText text={bi(locale, 'Archive file (.tar.gz)', 'ملف الأرشيف (.tar.gz)')} tokens={['.tar.gz']} />}>
              {({ id }) => (
                <input
                  id={id}
                  type="file"
                  accept=".tar.gz,.tgz,application/gzip"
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
                disabled={!sshHost.trim() || !sshUser.trim() || !workspace?.capabilities.cpanelImport}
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
            </div>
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
                options={plans.map(p => ({ value: p.id, label: p.name }))}
              />
            )}
          </Field>

          {activeImport && (
            <div className="space-y-3 rounded-control bg-subtle border border-line p-4">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <span className="font-mono text-[13px] font-semibold text-text">
                  <Bdi>{activeImport.filename}</Bdi>
                </span>
                <StatusBadge tone={importStateTone(activeImport.state)} label={stateLabel(locale, activeImport.state)} />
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
                      <li key={idx}>[{item.tag}] {item.message}</li>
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
  ], [locale, archiveFile, cpanelTargetUser, submitting, workspace, sshHost, sshPort, sshUser, sshFingerprint, sshHostKeys, transferKey, activeImport, plans, selectedPlanId])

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

  const progressRows = useMemo(() => {
    const progress = activeSession?.session.progress ?? {}
    const results = activeSession?.session.results ?? {}
    return [...new Set([...Object.keys(progress), ...Object.keys(results)])].sort().map(source => ({
      source,
      progress: progress[source] ?? null,
      result: results[source] ?? null,
    }))
  }, [activeSession])

  const progressColumns = useMemo<DataTableColumn<(typeof progressRows)[number]>[]>(() => [
    {
      id: 'account',
      header: bi(locale, 'Account', 'الحساب'),
      cell: row => (
        <div>
          <div className="font-mono font-medium"><Bdi>{row.source}</Bdi></div>
          {row.progress && row.progress.targetUsername !== row.source && (
            <div className="text-[12px] text-muted font-mono"><Bdi>{`→ ${row.progress.targetUsername}`}</Bdi></div>
          )}
        </div>
      ),
      mobileRole: 'primary',
    },
    {
      id: 'phase',
      header: bi(locale, 'Phase', 'المرحلة'),
      cell: row => {
        const phase = row.progress?.phase ?? '—'
        const tone = row.progress?.error || row.result?.rollbackFailed ? 'bad' : row.result?.rolledBack ? 'warn' : row.result ? 'ok' : 'info'
        return (
          <div className="space-y-1">
            <StatusBadge tone={tone} label={phase} />
            {row.progress?.error && <p className="text-[12px] text-bad">{row.progress.error}</p>}
            {row.result?.rolledBack && (
              <p className="text-[12px] text-muted">
                {row.result.rollbackFailed
                  ? bi(locale, 'Rollback failed: check the account by hand', 'فشل التراجع: افحص الحساب يدوياً')
                  : bi(locale, 'Rolled back', 'تم التراجع')}
              </p>
            )}
            {row.result?.live && (
              <p className="text-[12px] text-muted">
                {row.result.live.revertedAt
                  ? <>{bi(locale, 'Cutover reverted', 'تم التراجع عن التحويل')} <Bdi>{formatTimestamp(row.result.live.revertedAt, locale)}</Bdi></>
                  : <>{bi(locale, 'Cut over', 'تم التحويل')} <Bdi>{formatTimestamp(row.result.live.cutoverAt, locale)}</Bdi></>}
              </p>
            )}
            {row.result?.live && !row.result.live.revertedAt && activeSession && (
              <Button
                size="sm"
                variant="secondary"
                disabled={submitting}
                onClick={() => void handleRevertPreview(activeSession.session.id, row.source)}
              >
                {bi(locale, 'Revert cutover', 'التراجع عن التحويل')}
              </Button>
            )}
          </div>
        )
      },
      mobileRole: 'metric',
    },
    {
      id: 'copied',
      header: bi(locale, 'Copied', 'المنسوخ'),
      cell: row => row.result?.domains ? (
        <dl className="grid grid-cols-2 gap-x-4 gap-y-1 text-[12px]">
          <dt className="text-muted">{bi(locale, 'Domains', 'النطاقات')}</dt>
          <dd className="tabular-nums">{formatCount(row.result.domains.length, locale)}</dd>
          <dt className="text-muted">{bi(locale, 'Databases', 'قواعد البيانات')}</dt>
          <dd className="tabular-nums">{formatCount(row.result.databases?.length ?? 0, locale)}</dd>
          <dt className="text-muted">{bi(locale, 'Database users', 'مستخدمو قواعد البيانات')}</dt>
          <dd className="tabular-nums">{formatCount(row.result.databaseUsers ?? 0, locale)}</dd>
          <dt className="text-muted">{bi(locale, 'Mailboxes', 'صناديق البريد')}</dt>
          <dd className="tabular-nums">{formatCount(row.result.mailboxes ?? 0, locale)}</dd>
          <dt className="text-muted">{bi(locale, 'DNS zones', 'مناطق DNS')}</dt>
          <dd className="tabular-nums">{formatCount(row.result.zones?.length ?? 0, locale)}</dd>
          <dt className="text-muted">{bi(locale, 'Cron jobs', 'مهام Cron')}</dt>
          <dd className="tabular-nums">{formatCount(row.result.cronJobs ?? 0, locale)}</dd>
        </dl>
      ) : '—',
      mobileRole: 'secondary',
    },
    {
      id: 'dropped',
      header: bi(locale, 'Not copied', 'لم يُنسخ'),
      cell: row => row.result?.droppedDomains?.length ? (
        <ul className="space-y-1 text-[12px] font-mono">
          {row.result.droppedDomains.map(d => <li key={d}><Bdi>{d}</Bdi></li>)}
        </ul>
      ) : '—',
      mobileRole: 'secondary',
    },
  ], [locale, activeSession, submitting])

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
      cell: row => <StatusBadge tone={importStateTone(row.state)} label={stateLabel(locale, row.state)} />,
      mobileRole: 'metric',
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: row => (
        <Button
          variant="ghost"
          size="sm"
          leadingIcon={<Trash2 className="size-4" />}
          onClick={() => void handleDiscardImport(row)}
        >
          {t('common.delete')}
        </Button>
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
                    <Card>
                      <CardHeader
                        title={bi(locale, 'Transfer progress', 'تقدّم النقل')}
                        subtitle={<Bdi>{activeSession.summary.source || activeSession.session.id}</Bdi>}
                        actions={<StatusBadge tone={sessionStateTone(activeSession.session.state)} label={stateLabel(locale, activeSession.session.state)} />}
                      />
                      <CardBody className="space-y-4">
                        {activeSession.session.state === 'applying' && (
                          <p role="status" className="text-sm text-text-2">
                            {bi(locale, 'The copy is running. This view updates as each account moves.', 'النسخ قيد التشغيل. يتحدّث هذا العرض مع نقل كل حساب.')}
                          </p>
                        )}
                        {activeSession.session.error && TRANSFER_FINAL_STATES.includes(activeSession.session.state) && (
                          <ErrorState message={activeSession.session.error} />
                        )}
                        <DataTable
                          rows={progressRows}
                          columns={progressColumns}
                          getRowId={r => r.source}
                          getRowLabel={r => r.source}
                          searchable={false}
                          emptyTitle={bi(locale, 'Nothing has run yet', 'لم يُشغَّل شيء بعد')}
                          emptyDescription={bi(
                            locale,
                            'Run a reviewed session to copy its accounts. Each account shows its phase and what was copied.',
                            'شغّل جلسة تمت مراجعتها لنسخ حساباتها. يظهر لكل حساب مرحلته وما نُسخ منه.',
                          )}
                        />
                      </CardBody>
                    </Card>
                  )}

                  <ConfirmDialog
                    open={revertPreview !== null}
                    onOpenChange={(open) => { if (!open) setRevertPreview(null) }}
                    title={bi(locale, 'Revert cutover', 'التراجع عن التحويل')}
                    description={revertPreview ? describeLoss(revertPreview.preview) : ''}
                    targetLabel={revertPreview?.preview.account}
                    confirmLabel={bi(locale, 'Revert', 'تراجع')}
                    destructive
                    onConfirm={async () => {
                      if (!revertPreview) return
                      try {
                        await apiPatch(`/api/transfers/sessions/${revertPreview.sessionId}`, {
                          action: 'revert',
                          account: revertPreview.preview.account,
                          confirmation: revertPreview.preview.digest,
                        })
                        pushToast({ title: bi(locale, 'Cutover reverted', 'تم التراجع عن التحويل'), tone: 'ok' })
                        await loadAll()
                      } catch (err) {
                        const info = extractErrorInfo(err, locale)
                        pushToast({ title: t('states.errorDefaultTitle'), description: info.message, tone: info.unknownOutcome ? 'warn' : 'bad' })
                        await loadAll()
                      }
                    }}
                  />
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
