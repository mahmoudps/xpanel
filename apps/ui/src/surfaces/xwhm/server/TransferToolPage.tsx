import { RefreshCw, Trash2, Upload } from 'lucide-react'
import { useCallback, useEffect, useMemo, useState } from 'react'
import {
  Bdi,
  Button,
  Card,
  CardBody,
  CardHeader,
  DataTable,
  ErrorState,
  Field,
  Input,
  LiveReadState,
  PageHeader,
  Select,
  Skeleton,
  StatusBadge,
  Tabs,
  Wizard,
  useToast,
  type DataTableColumn,
  type WizardStep,
} from '../../../components/index.ts'
import { apiDelete, apiGet, apiPatch, apiPost, apiPut } from '../../../lib/api-client.ts'
import { formatBytes } from '../../../lib/formatters.ts'
import { liveWsClient } from '../../../lib/ws-client.ts'
import {
  bi,
  extractErrorInfo,
  formatCount,
  formatTimestamp,
  readFileAsBase64Chunk,
  usePageIdentity,
  type WorkspacePageProps,
} from './shared.tsx'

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

interface TransferSessionEntry {
  readonly session: {
    readonly id: string
    readonly state: string
    readonly createdAt: string
    readonly reviewDigest?: string | null
  }
  readonly revision: string
  readonly summary: {
    readonly source: string
    readonly state: string
    readonly foundCount: number | null
    readonly selectedCount: number | null
    readonly conflictCount: number | null
    readonly unresolvedConflictCount: number | null
    readonly readyCount: number | null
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

  const [loading, setLoading] = useState(true)
  const [error, setError] = useState<{ message: string; unknownOutcome: boolean } | null>(null)
  const [workspace, setWorkspace] = useState<TransferWorkspaceResponse | null>(null)
  const [plans, setPlans] = useState<readonly PlanItem[]>([])
  const [credentials, setCredentials] = useState<{ revision: string; items: readonly TransferCredential[] }>({
    revision: '',
    items: [],
  })

  // cPanel archive wizard state
  const [archiveFile, setArchiveFile] = useState<File | null>(null)
  const [cpanelTargetUser, setCpanelTargetUser] = useState('')
  const [sshHost, setSshHost] = useState('')
  const [sshPort, setSshPort] = useState('22')
  const [sshUser, setSshUser] = useState('')
  const [sshFingerprint, setSshFingerprint] = useState('')
  const [selectedImportId, setSelectedImportId] = useState('')
  const [selectedPlanId, setSelectedPlanId] = useState('')
  const [importProgress, setImportProgress] = useState<{ status: 'running' | 'succeeded' | 'failed'; message: string; percent?: number } | null>(null)

  // Remote xPanel transfer state
  const [credLabel, setCredLabel] = useState('')
  const [credToken, setCredToken] = useState('')
  const [sourceUrl, setSourceUrl] = useState('')
  const [sourceCredId, setSourceCredId] = useState('')
  const [sourceTlsPin, setSourceTlsPin] = useState('')
  const [submitting, setSubmitting] = useState(false)

  const loadAll = useCallback(async () => {
    setLoading(true)
    setError(null)
    try {
      const [ws, plansRes, credsRes] = await Promise.all([
        apiGet<TransferWorkspaceResponse>('/api/transfers/sessions'),
        apiGet<{ plans: readonly PlanItem[] }>('/api/plans'),
        apiGet<{ revision: string; credentials: readonly TransferCredential[] }>('/api/transfers/credentials'),
      ])
      setWorkspace(ws)
      setPlans(plansRes.plans)
      setCredentials({ revision: credsRes.revision, items: credsRes.credentials })
      if (!selectedPlanId && plansRes.plans[0]) setSelectedPlanId(plansRes.plans[0].id)
      if (!selectedImportId && ws.cpanelImports[0]) setSelectedImportId(ws.cpanelImports[0].id)
      if (!sourceCredId && credsRes.credentials[0]) setSourceCredId(credsRes.credentials[0].id)
    } catch (err) {
      setError(extractErrorInfo(err, locale))
    } finally {
      setLoading(false)
    }
  }, [locale, selectedPlanId, selectedImportId, sourceCredId])

  useEffect(() => {
    void loadAll()
  }, [loadAll])

  useEffect(() => {
    return liveWsClient.subscribe((event) => {
      if (event.type.startsWith('transfer.')) {
        void loadAll()
      }
    })
  }, [loadAll])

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
      })
      await apiPatch(`/api/transfers/sessions/${res.session.id}`, {
        expectedRevision: res.revision,
        action: 'discover',
      })
      pushToast({ title: bi(locale, 'Transfer session discovered', 'تم إنشاء واكتشاف جلسة النقل'), tone: 'ok' })
      await loadAll()
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      pushToast({ title: t('states.errorDefaultTitle'), description: info.message, tone: 'bad' })
    } finally {
      setSubmitting(false)
    }
  }

  const cpanelSteps = useMemo<WizardStep[]>(() => [
    {
      id: 'acquire',
      title: bi(locale, 'Upload or fetch cPanel archive', 'رفع أو جلب أرشيف cPanel'),
      description: bi(locale, 'Upload a cpmove-*.tar.gz archive or fetch directly over SSH.', 'ارفع أرشيف cpmove-*.tar.gz أو اجلبه مباشرة عبر SSH.'),
      content: (
        <div className="space-y-6">
          <div className="ds-form">
            <Field label={bi(locale, 'Archive file (.tar.gz)', 'ملف الأرشيف (.tar.gz)')}>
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
            <h3 className="m-0 text-[15px] font-semibold text-text">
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
            <div>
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
                <StatusBadge tone={importStateTone(activeImport.state)} label={activeImport.state} />
              </div>
              {activeImport.conflicts.length > 0 && (
                <div className="space-y-1">
                  <p className="m-0 text-[13px] font-semibold text-bad">{bi(locale, 'Conflicts detected', 'تم اكتشاف تعارضات')}</p>
                  {activeImport.conflicts.map((c, idx) => (
                    <p key={idx} className="m-0 text-[12px] text-bad font-mono">
                      <Bdi>{c.kind}: {c.value}</Bdi>
                    </p>
                  ))}
                </div>
              )}
              {activeImport.unmapped.length > 0 && (
                <div className="space-y-1">
                  <p className="m-0 text-[13px] font-semibold text-warn">{bi(locale, 'Unmapped items', 'عناصر غير منقولة')}</p>
                  <ul className="m-0 ps-5 space-y-1 text-[12px] text-text-2">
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
          <p className="m-0">
            {bi(locale, 'Selected archive:', 'الأرشيف المحدد:')}{' '}
            <strong className="font-mono text-text"><Bdi>{activeImport?.filename ?? '—'}</Bdi></strong>
          </p>
          <p className="m-0">
            {bi(locale, 'State:', 'الحالة:')}{' '}
            <StatusBadge tone={activeImport ? importStateTone(activeImport.state) : 'neutral'} label={activeImport?.state ?? '—'} />
          </p>
        </div>
      ),
    },
  ], [locale, archiveFile, cpanelTargetUser, submitting, workspace, sshHost, sshPort, sshUser, sshFingerprint, activeImport, plans, selectedPlanId])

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
      cell: row => <StatusBadge tone="info" label={row.summary.state} />,
      mobileRole: 'secondary',
    },
    {
      id: 'createdAt',
      header: bi(locale, 'Created', 'تاريخ الإنشاء'),
      cell: row => <span data-ds-ts="true"><Bdi>{formatTimestamp(row.session.createdAt, locale)}</Bdi></span>,
    },
  ], [locale, t])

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
      cell: row => <StatusBadge tone={importStateTone(row.state)} label={row.state} />,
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
                        <Button variant="primary" loading={submitting} disabled={!sourceUrl.trim() || !sourceCredId} onClick={() => void handleCreateSession()}>
                          {bi(locale, 'Connect & discover', 'اتصال واكتشاف')}
                        </Button>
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
                </div>
              ),
            },
          ]}
        />
      )}
    </div>
  )
}
