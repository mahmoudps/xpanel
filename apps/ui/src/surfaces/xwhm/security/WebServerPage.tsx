import { useMemo, useState } from 'react'
import { AlertTriangle, CheckCircle2, Eye, RefreshCw, Save } from 'lucide-react'
import {
  Bdi,
  Button,
  Card,
  CardBody,
  CardFooter,
  CardHeader,
  Columns,
  ConfirmDialog,
  Field,
  Input,
  LiveFormNotice,
  Select,
  StatusBadge,
  Switch,
  Tabs,
  useForm,
  useToast,
} from '../../../components/index.ts'
import { apiGet, apiPost, apiPut } from '../../../lib/api-client.ts'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import { stateLabel } from '../../../lib/state-labels.ts'
import { webStackName } from '../../../lib/web-stack.ts'
import { describeApiError, describeReconcile, useSecurityText } from './i18n.ts'
import { FactGrid, HostNoticeCard, SecurityPageShell, WithStatus } from './shared.tsx'
import type { WorkspacePageProps } from './types.ts'
import './messages.ts'

interface ServerWebSettings {
  readonly timeoutSec: number
  readonly clientMaxBodyMb: number
  readonly tlsProtocols: string[]
  readonly tlsCiphers: string
  readonly gzip: { readonly enabled: boolean; readonly level: number }
  readonly directoryIndex: string[]
  readonly rlimitMemMb: number | null
  readonly rlimitCpuSec: number | null
  readonly includes: {
    readonly apachePreMain: string
    readonly apachePreVhost: string
    readonly apachePostVhost: string
    readonly nginxHttp: string
  }
}

interface ServerSettingsPayload {
  readonly settings: {
    readonly hostname: string
    readonly nameservers: string[]
    readonly adminEmail: string
    readonly engine: 'apache' | 'openlitespeed'
    readonly apacheMpm: 'itk' | 'prefork' | 'event' | 'worker'
    readonly panelPort: number
    readonly sshPort: number
    readonly backendPort: number
    readonly backendTlsPort: number
    readonly nginx: {
      readonly workerProcesses: number | 'auto'
      readonly workerConnections: number
      readonly workerRlimitNofile: number
      readonly multiAccept: boolean
      readonly keepaliveTimeoutSec: number
    }
    readonly apache: {
      readonly startServers: number
      readonly minSpareServers: number
      readonly maxSpareServers: number
      readonly maxRequestWorkers: number
      readonly maxConnectionsPerChild: number
      readonly serverLimit: number
    }
    readonly web?: ServerWebSettings
  } | null
  readonly setupComplete: boolean
}

interface WebStackProfile {
  readonly id: string
  readonly name: string
  readonly engine: 'apache' | 'openlitespeed'
  readonly mpm: 'itk'
  readonly edge: 'nginx'
  readonly modules: readonly string[]
  readonly phpVersions: readonly string[]
  readonly phpExtensions: readonly string[]
  readonly extraPackages: readonly string[]
  readonly summary: string
}

interface WebStackResponse {
  readonly hostConnected?: boolean
  readonly profiles?: readonly WebStackProfile[]
  readonly availableModules?: readonly string[]
  readonly availablePhpVersions?: readonly string[]
  readonly availablePhpExtensions?: readonly string[]
  readonly current?: {
    readonly profileId: string
    readonly engine: 'apache' | 'openlitespeed'
    readonly mpm: 'itk'
    readonly modules: readonly string[]
    readonly phpVersions: readonly string[]
    readonly phpExtensions: readonly string[]
    readonly extraPackages: readonly string[]
  } | null
}

interface WebStackPreviewResponse {
  readonly valid?: boolean
  readonly warnings?: readonly string[]
  readonly packages?: readonly string[]
  readonly summary?: string
}

interface OlsResponse {
  readonly observedAt: string
  readonly installed: boolean
  readonly state: string
  readonly unit: string | null
  readonly active: boolean | null
  readonly enabled: boolean | null
  readonly binaryPath: string
  readonly configPath: string
  readonly hostConnected: boolean
}

const DEFAULT_WEB: ServerWebSettings = {
  timeoutSec: 300,
  clientMaxBodyMb: 128,
  tlsProtocols: ['TLSv1.2', 'TLSv1.3'],
  tlsCiphers: 'ECDHE+AESGCM:ECDHE+CHACHA20',
  gzip: { enabled: true, level: 5 },
  directoryIndex: ['index.php', 'index.html', 'index.htm'],
  rlimitMemMb: null,
  rlimitCpuSec: null,
  includes: { apachePreMain: '', apachePreVhost: '', apachePostVhost: '', nginxHttp: '' },
}

export function WebServerPage(props: WorkspacePageProps) {
  const { locale, t, formatTs } = useSecurityText()
  const { pushToast } = useToast()

  const [tab, setTab] = useState<'engine' | 'directives' | 'stack'>('engine')
  const [saving, setSaving] = useState(false)
  const edgeCheck = useForm()

  const { data, loading, error, reload: loadData } = useLiveResource(
    async (signal) => {
      const [settingsRes, stackRes, olsRes] = await Promise.allSettled([
        apiGet<ServerSettingsPayload>('/api/server/settings', { signal }),
        apiGet<WebStackResponse>('/api/server/web-stack', { signal }),
        apiGet<OlsResponse>('/api/server/services/openlitespeed', { signal }),
      ])
      if (settingsRes.status === 'rejected') throw settingsRes.reason
      return {
        settingsResp: settingsRes.value,
        webStack: stackRes.status === 'fulfilled' ? stackRes.value : null,
        ols: olsRes.status === 'fulfilled' ? olsRes.value : null,
      }
    },
    { topics: ['state', 'job', 'host:services'] },
  )
  const settingsResp = data?.settingsResp ?? null
  const webStack = data?.webStack ?? null
  const ols = data?.ols ?? null

  // Editable engine & worker state, and HTTP/TLS directives: one saved settings form
  const savedSettings = useMemo(() => {
    const st = settingsResp?.settings
    if (!st) return null
    const w = st.web ?? DEFAULT_WEB
    return {
      engine: st.engine,
      apacheMpm: st.apacheMpm,
      workerProcesses: String(st.nginx.workerProcesses),
      workerConnections: String(st.nginx.workerConnections),
      keepaliveTimeoutSec: String(st.nginx.keepaliveTimeoutSec),
      multiAccept: st.nginx.multiAccept,
      maxRequestWorkers: String(st.apache.maxRequestWorkers),
      serverLimit: String(st.apache.serverLimit),
      timeoutSec: String(w.timeoutSec),
      clientMaxBodyMb: String(w.clientMaxBodyMb),
      tls12: w.tlsProtocols.includes('TLSv1.2'),
      tls13: w.tlsProtocols.includes('TLSv1.3'),
      tlsCiphers: w.tlsCiphers,
      gzipEnabled: w.gzip.enabled,
      gzipLevel: String(w.gzip.level),
      rlimitMemMb: w.rlimitMemMb === null ? '' : String(w.rlimitMemMb),
      rlimitCpuSec: w.rlimitCpuSec === null ? '' : String(w.rlimitCpuSec),
    }
  }, [settingsResp])
  const settingsForm = useLiveForm(savedSettings, {
    engine: 'apache' as 'apache' | 'openlitespeed',
    apacheMpm: 'itk' as 'itk' | 'prefork' | 'event' | 'worker',
    workerProcesses: 'auto',
    workerConnections: '1024',
    keepaliveTimeoutSec: '65',
    multiAccept: true,
    maxRequestWorkers: '150',
    serverLimit: '256',
    timeoutSec: '300',
    clientMaxBodyMb: '128',
    tls12: true,
    tls13: true,
    tlsCiphers: DEFAULT_WEB.tlsCiphers,
    gzipEnabled: true,
    gzipLevel: '5',
    rlimitMemMb: '',
    rlimitCpuSec: '',
  })
  const {
    engine,
    apacheMpm,
    workerProcesses,
    workerConnections,
    keepaliveTimeoutSec,
    multiAccept,
    maxRequestWorkers,
    serverLimit,
    timeoutSec,
    clientMaxBodyMb,
    tls12,
    tls13,
    tlsCiphers,
    gzipEnabled,
    gzipLevel,
    rlimitMemMb,
    rlimitCpuSec,
  } = settingsForm.values
  const setEngine = (value: 'apache' | 'openlitespeed') => settingsForm.set('engine', value)
  const setApacheMpm = (value: 'itk' | 'prefork' | 'event' | 'worker') => settingsForm.set('apacheMpm', value)
  const setWorkerProcesses = (value: string) => settingsForm.set('workerProcesses', value)
  const setWorkerConnections = (value: string) => settingsForm.set('workerConnections', value)
  const setKeepaliveTimeoutSec = (value: string) => settingsForm.set('keepaliveTimeoutSec', value)
  const setMultiAccept = (value: boolean) => settingsForm.set('multiAccept', value)
  const setMaxRequestWorkers = (value: string) => settingsForm.set('maxRequestWorkers', value)
  const setServerLimit = (value: string) => settingsForm.set('serverLimit', value)
  const setTimeoutSec = (value: string) => settingsForm.set('timeoutSec', value)
  const setClientMaxBodyMb = (value: string) => settingsForm.set('clientMaxBodyMb', value)
  const setTls12 = (value: boolean) => settingsForm.set('tls12', value)
  const setTls13 = (value: boolean) => settingsForm.set('tls13', value)
  const setTlsCiphers = (value: string) => settingsForm.set('tlsCiphers', value)
  const setGzipEnabled = (value: boolean) => settingsForm.set('gzipEnabled', value)
  const setGzipLevel = (value: string) => settingsForm.set('gzipLevel', value)
  const setRlimitMemMb = (value: string) => settingsForm.set('rlimitMemMb', value)
  const setRlimitCpuSec = (value: string) => settingsForm.set('rlimitCpuSec', value)

  // Stack builder state: the current stack, or the first profile when none is installed
  const savedStack = useMemo(() => {
    if (!settingsResp) return null
    if (webStack?.current) {
      return {
        profileId: webStack.current.profileId,
        modules: [...webStack.current.modules],
        php: [...webStack.current.phpVersions],
      }
    }
    const first = webStack?.profiles?.[0]
    if (first) return { profileId: first.id, modules: [...first.modules], php: [...first.phpVersions] }
    return null
  }, [settingsResp, webStack])
  const stackForm = useLiveForm(savedStack, { profileId: 'apache-itk-fpm', modules: [] as string[], php: ['8.3'] })
  const { profileId: selectedProfileId, modules: selectedModules, php: selectedPhp } = stackForm.values
  const setSelectedProfileId = (value: string) => stackForm.set('profileId', value)
  const setSelectedModules = (next: string[] | ((prev: string[]) => string[])) =>
    stackForm.setValues((current) => ({
      ...current,
      modules: typeof next === 'function' ? next(current.modules) : next,
    }))
  const setSelectedPhp = (next: string[] | ((prev: string[]) => string[])) =>
    stackForm.setValues((current) => ({ ...current, php: typeof next === 'function' ? next(current.php) : next }))
  const [previewResult, setPreviewResult] = useState<WebStackPreviewResponse | null>(null)
  const [previewPending, setPreviewPending] = useState(false)

  const [switchAsked, setSwitchAsked] = useState(false)
  /** OpenLiteSpeed reads only the rewrite rules of a `.htaccess`, so a switch to it opens protected folders. */
  const saveOrAsk = () => {
    if (engine === 'openlitespeed' && settingsResp?.settings?.engine === 'apache') setSwitchAsked(true)
    else void handleSaveSettings()
  }

  const handleSaveSettings = async () => {
    if (!settingsResp?.settings || !edgeCheck.check()) return
    const protocols: string[] = []
    if (tls12) protocols.push('TLSv1.2')
    if (tls13) protocols.push('TLSv1.3')
    if (protocols.length === 0) {
      pushToast({
        tone: 'bad',
        title: t('xwhmSecurity.common.selectLeastOneTlsProtocol'),
      })
      return
    }
    setSaving(true)
    try {
      const s = settingsResp.settings
      const prevWeb = s.web ?? DEFAULT_WEB
      const parsedProc = workerProcesses.trim().toLowerCase() === 'auto' ? 'auto' : Number(workerProcesses)
      const payload = {
        hostname: s.hostname,
        nameservers: s.nameservers,
        adminEmail: s.adminEmail,
        engine,
        apacheMpm,
        panelPort: s.panelPort,
        sshPort: s.sshPort,
        backendPort: s.backendPort,
        backendTlsPort: s.backendTlsPort,
        nginx: {
          ...s.nginx,
          workerProcesses: parsedProc,
          workerConnections: Number(workerConnections),
          keepaliveTimeoutSec: Number(keepaliveTimeoutSec),
          multiAccept,
        },
        apache: {
          ...s.apache,
          maxRequestWorkers: Number(maxRequestWorkers),
          serverLimit: Number(serverLimit),
        },
        web: {
          ...prevWeb,
          timeoutSec: Number(timeoutSec),
          clientMaxBodyMb: Number(clientMaxBodyMb),
          tlsProtocols: protocols,
          tlsCiphers: tlsCiphers.trim(),
          gzip: { enabled: gzipEnabled, level: Number(gzipLevel) },
          rlimitMemMb: rlimitMemMb.trim() ? Number(rlimitMemMb) : null,
          rlimitCpuSec: rlimitCpuSec.trim() ? Number(rlimitCpuSec) : null,
        },
        markSetupComplete: false,
      }
      const res = await apiPut<{ reconcile?: { status?: string } | null }>('/api/server/settings', payload)
      settingsForm.markSaved()
      const rec = describeReconcile(res?.reconcile?.status ?? 'requested', locale)
      pushToast({
        tone: rec.tone === 'bad' ? 'warn' : 'ok',
        title: t('xwhmSecurity.webServer.webServerConfigurationSaved'),
        description: rec.label,
      })
      await loadData()
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: t('xwhmSecurity.common.saveRefused'),
        description: describeApiError(err, locale).message,
      })
    } finally {
      setSaving(false)
    }
  }

  const activeProfile = webStack?.profiles?.find((p) => p.id === selectedProfileId) ?? webStack?.profiles?.[0] ?? null

  const buildSelectionBody = () => ({
    profileId: selectedProfileId,
    engine: activeProfile?.engine ?? engine,
    mpm: 'itk',
    modules: selectedModules,
    phpVersions: selectedPhp,
    phpExtensions: activeProfile?.phpExtensions ?? ['mbstring', 'intl', 'gd', 'curl', 'xml', 'zip', 'pdo_mysql', 'opcache'],
    extraPackages: activeProfile?.extraPackages ?? ['nginx-edge'],
  })

  const handlePreviewStack = async () => {
    setPreviewPending(true)
    try {
      const res = await apiPost<WebStackPreviewResponse>('/api/server/web-stack/preview', buildSelectionBody())
      setPreviewResult(res)
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: t('xwhmSecurity.common.previewFailed'),
        description: describeApiError(err, locale).message,
      })
    } finally {
      setPreviewPending(false)
    }
  }

  const handleApplyStack = async () => {
    setSaving(true)
    try {
      await apiPost('/api/server/web-stack/apply', buildSelectionBody())
      stackForm.markSaved()
      pushToast({
        tone: 'ok',
        // The agent queues a host job that installs and verifies the stack; nothing is applied yet.
        title: t('xwhmSecurity.webServer.webStackBuildQueued'),
      })
      setPreviewResult(null)
      await loadData()
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: t('xwhmSecurity.webServer.applyFailed'),
        description: describeApiError(err, locale).message,
      })
    } finally {
      setSaving(false)
    }
  }

  const handleOlsAction = async (action: 'start' | 'stop' | 'restart' | 'enable' | 'disable') => {
    setSaving(true)
    try {
      await apiPost('/api/server/services/openlitespeed/action', { action })
      pushToast({
        tone: 'ok',
        title: t('xwhmSecurity.webServer.openlitespeedUpdated'),
        description: action,
      })
      await loadData()
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: t('xwhmSecurity.webServer.actionFailed'),
        description: describeApiError(err, locale).message,
      })
    } finally {
      setSaving(false)
    }
  }

  const s = settingsResp?.settings
  // Switching to OpenLiteSpeed needs it installed; the server answers the same refusal.
  const olsSwitchBlocked = s?.engine !== 'openlitespeed' && ols?.installed !== true

  return (
    <SecurityPageShell
      {...props}
      loading={loading}
      error={error}
      onRetry={() => void loadData()}
      // The stack has its own buttons.
      primaryAction={tab === 'stack' ? undefined : {
        label: t('xwhmSecurity.common.saveChanges'),
        icon: <Save className="size-4" aria-hidden="true" />,
        disabled: saving || !s,
        onClick: saveOrAsk,
      }}
      secondaryActions={[
        {
          id: 'refresh',
          label: t('common.refresh'),
          icon: <RefreshCw className="size-4" aria-hidden="true" />,
          onSelect: () => void loadData(),
        },
      ]}
    >
      {!s ? (
        <HostNoticeCard
          title={t('xwhmSecurity.webServer.serverSetupIncomplete')}
          message={t('xwhmSecurity.webServer.completeInitialServerSetupBefore')}
          onRefresh={() => void loadData()}
        />
      ) : (
        <Tabs
          value={tab}
          onValueChange={(next) => setTab(next as 'engine' | 'directives' | 'stack')}
          items={[
            {
              value: 'engine',
              label: t('xwhmSecurity.webServer.engineWorkers'),
              content: (
                <div className="space-y-6">
                  <FactGrid
                    items={[
                      {
                        id: 'edge',
                        label: t('xwhmSecurity.webServer.edgeReverseProxy'),
                        value: 'NGINX',
                        badge: { tone: 'ok', label: t('xwhmSecurity.webServer.activeEdge') },
                      },
                      {
                        id: 'backend',
                        label: t('xwhmSecurity.webServer.webEngine'),
                        value: webStackName(engine),
                      },
                      {
                        id: 'ports',
                        label: t('xwhmSecurity.webServer.loopbackBackendPorts'),
                        value: `${s.backendPort} / ${s.backendTlsPort}`,
                        technical: true,
                      },
                      {
                        id: 'ols-state',
                        label: t('xwhmSecurity.webServer.openlitespeedDaemon'),
                        value: ols?.installed
                          ? ols.active
                            ? t('common.active')
                            : t('xwhmSecurity.common.inactive')
                          : t('xwhmSecurity.common.notInstalled'),
                        badge: ols?.installed
                          ? { tone: ols.active ? 'ok' : 'warn', label: stateLabel(locale, ols.state) }
                          : { tone: 'neutral', label: t('common.optional') },
                      },
                    ]}
                  />

                  <Columns peers>
                    <Card>
                      <CardHeader
                        title={t('xwhmSecurity.webServer.webBackendApacheMpm')}
                        subtitle={t('xwhmSecurity.webServer.configureOriginWebEngineWorker')}
                      />
                      <CardBody>
                        <div className="ds-form">
                          <LiveFormNotice form={settingsForm} />
                          <Field
                            label={t('xwhmSecurity.webServer.webEngine')}
                            hint={olsSwitchBlocked
                              ? t('xwhmSecurity.webServer.openlitespeedNotInstalledServerBuild')
                              : undefined}
                          >
                            {({ id }) => (
                              <Select
                                id={id}
                                value={engine}
                                onValueChange={(v) => setEngine(v as 'apache' | 'openlitespeed')}
                                options={[
                                  { value: 'apache', label: webStackName('apache') },
                                  { value: 'openlitespeed', label: webStackName('openlitespeed'), disabled: olsSwitchBlocked },
                                ]}
                              />
                            )}
                          </Field>
                          <Field
                            label={t('xwhmSecurity.webServer.apacheMpm')}
                            hint={t('xwhmSecurity.webServer.mpmItkEnforcesPeraccountLinux')}
                          >
                            {({ id }) => (
                              <Select
                                id={id}
                                value={apacheMpm}
                                onValueChange={(v) => setApacheMpm(v as 'itk' | 'prefork' | 'event' | 'worker')}
                                disabled={engine !== 'apache'}
                                options={[
                                  { value: 'itk', label: t('xwhmSecurity.webServer.mpmItkPeraccountIsolation') },
                                  { value: 'event', label: 'mpm_event' },
                                  { value: 'worker', label: 'mpm_worker' },
                                  { value: 'prefork', label: 'mpm_prefork' },
                                ]}
                              />
                            )}
                          </Field>
                          <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
                            <Field label={t('xwhmSecurity.webServer.maxRequestWorkers')}>
                              {({ id }) => (
                                <Input
                                  id={id}
                                  type="number"
                                  value={maxRequestWorkers}
                                  onChange={(e) => setMaxRequestWorkers(e.target.value)}
                                  technicalLtr
                                />
                              )}
                            </Field>
                            <Field label={t('xwhmSecurity.webServer.serverLimit')}>
                              {({ id }) => (
                                <Input
                                  id={id}
                                  type="number"
                                  value={serverLimit}
                                  onChange={(e) => setServerLimit(e.target.value)}
                                  technicalLtr
                                />
                              )}
                            </Field>
                          </div>
                        </div>
                      </CardBody>
                      {ols?.installed && (
                        <CardFooter>
                          <Button variant="secondary" size="sm" onClick={() => void handleOlsAction('restart')} disabled={saving}>
                            {t('xwhmSecurity.webServer.restartOpenlitespeed')}
                          </Button>
                        </CardFooter>
                      )}
                    </Card>

                    <Card form={edgeCheck}>
                      <CardHeader
                        title={t('xwhmSecurity.webServer.nginxEdgeTuning')}
                        subtitle={t('xwhmSecurity.webServer.edgeWorkerProcessesConnectionsKeepalive')}
                      />
                      <CardBody>
                        <div className="ds-form">
                          <Field label={t('xwhmSecurity.webServer.workerProcesses')}>
                            {({ id }) => (
                              <Input
                                id={id}
                                value={workerProcesses}
                                onChange={(e) => setWorkerProcesses(e.target.value)}
                                placeholder="auto"
                                technicalLtr
                              />
                            )}
                          </Field>
                          <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
                            <Field label={t('xwhmSecurity.webServer.workerConnections')}>
                              {({ id }) => (
                                <Input
                                  id={id}
                                  type="number"
                                  value={workerConnections}
                                  onChange={(e) => setWorkerConnections(e.target.value)}
                                  technicalLtr
                                />
                              )}
                            </Field>
                            <Field label={t('xwhmSecurity.webServer.keepaliveTimeoutS')}>
                              {({ id }) => (
                                <Input
                                  id={id}
                                  type="number"
                                  value={keepaliveTimeoutSec}
                                  onChange={(e) => setKeepaliveTimeoutSec(e.target.value)}
                                  technicalLtr
                                />
                              )}
                            </Field>
                          </div>
                          <Field
                            label={`${t('common.largestUpload')} (MiB)`}
                            hint={t('xwhmSecurity.webServer.largestUploadSetsNginxPhp')}
                            required
                          >
                            {({ id }) => (
                              <Input
                                id={id}
                                type="number"
                                min={1}
                                max={10240}
                                step={1}
                                value={clientMaxBodyMb}
                                onChange={(e) => setClientMaxBodyMb(e.target.value)}
                                technicalLtr
                              />
                            )}
                          </Field>
                          <Switch
                            checked={multiAccept}
                            onCheckedChange={setMultiAccept}
                            label={t('xwhmSecurity.webServer.multiacceptConnections')}
                            description={t('xwhmSecurity.webServer.acceptAllQueuedNewConnections')}
                          />
                        </div>
                      </CardBody>
                    </Card>
                  </Columns>
                </div>
              ),
            },
            {
              value: 'directives',
              label: t('xwhmSecurity.webServer.httpTlsCompression'),
              content: (
                <Card>
                  <CardHeader
                    title={t('xwhmSecurity.webServer.globalHttpTlsDirectives')}
                    subtitle={t('xwhmSecurity.webServer.validatedAgainstNginxTApachectl')}
                  />
                  <CardBody>
                    <div className="grid grid-cols-1 md:grid-cols-2 gap-6">
                      <div className="ds-form">
                        <LiveFormNotice form={settingsForm} />
                        <Field label={t('xwhmSecurity.webServer.requestTimeoutSeconds')}>
                          {({ id }) => (
                            <Input
                              id={id}
                              type="number"
                              value={timeoutSec}
                              onChange={(e) => setTimeoutSec(e.target.value)}
                              technicalLtr
                            />
                          )}
                        </Field>
                        <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
                          <Field label={t('xwhmSecurity.webServer.rlimitMemoryMib')}>
                            {({ id }) => (
                              <Input
                                id={id}
                                type="number"
                                value={rlimitMemMb}
                                onChange={(e) => setRlimitMemMb(e.target.value)}
                                placeholder={t('xwhmSecurity.webServer.unset')}
                                technicalLtr
                              />
                            )}
                          </Field>
                          <Field label={t('xwhmSecurity.webServer.rlimitCpuSeconds')}>
                            {({ id }) => (
                              <Input
                                id={id}
                                type="number"
                                value={rlimitCpuSec}
                                onChange={(e) => setRlimitCpuSec(e.target.value)}
                                placeholder={t('xwhmSecurity.webServer.unset')}
                                technicalLtr
                              />
                            )}
                          </Field>
                        </div>
                        <div className="grid grid-cols-1 sm:grid-cols-2 gap-4 items-end">
                          <Switch
                            checked={gzipEnabled}
                            onCheckedChange={setGzipEnabled}
                            label={t('xwhmSecurity.webServer.gzipCompression')}
                          />
                          <Field label={t('xwhmSecurity.webServer.compressionLevel19')}>
                            {({ id }) => (
                              <Input
                                id={id}
                                type="number"
                                min={1}
                                max={9}
                                value={gzipLevel}
                                onChange={(e) => setGzipLevel(e.target.value)}
                                disabled={!gzipEnabled}
                                technicalLtr
                              />
                            )}
                          </Field>
                        </div>
                      </div>

                      <div className="ds-form">
                        <Switch
                          checked={tls12}
                          onCheckedChange={setTls12}
                          label="TLS 1.2"
                          description={t('xwhmSecurity.webServer.standardCompatibilityModernAeadCiphers')}
                        />
                        <Switch
                          checked={tls13}
                          onCheckedChange={setTls13}
                          label="TLS 1.3"
                          description={t('xwhmSecurity.webServer.lowlatencyModernTlsHandshake')}
                        />
                        <Field label={t('xwhmSecurity.common.tlsCipherSuite')}>
                          {({ id }) => (
                            <Input
                              id={id}
                              value={tlsCiphers}
                              onChange={(e) => setTlsCiphers(e.target.value)}
                              technicalLtr
                            />
                          )}
                        </Field>
                      </div>
                    </div>
                  </CardBody>
                  <CardFooter>
                    <Button
                      variant="primary"
                      loading={saving}
                      onClick={saveOrAsk}
                    >
                      {t('xwhmSecurity.common.saveChanges')}
                    </Button>
                  </CardFooter>
                </Card>
              ),
            },
            {
              value: 'stack',
              label: t('xwhmSecurity.webServer.stackBuilder'),
              content: (
                <WithStatus
                  status={previewResult && (
                    <Card>
                      <CardHeader
                        title={
                          <span className="flex items-center gap-2">
                            {previewResult.valid === false
                              ? <AlertTriangle className="size-4 shrink-0 text-warn" aria-hidden="true" />
                              : <CheckCircle2 className="size-4 shrink-0 text-ok" aria-hidden="true" />}
                            {t('xwhmSecurity.webServer.stackPlanPreview')}
                          </span>
                        }
                      />
                      <CardBody className="space-y-2 text-[13px]">
                        {previewResult.summary && <p className="text-text-2">{previewResult.summary}</p>}
                        {previewResult.warnings && previewResult.warnings.length > 0 && (
                          <ul className="text-warn">
                            {previewResult.warnings.map((w, i) => (
                              <li key={i}>{w}</li>
                            ))}
                          </ul>
                        )}
                      </CardBody>
                    </Card>
                  )}
                >
                  <Card>
                    <CardHeader
                      title={t('xwhmSecurity.webServer.webStackProfileModules')}
                      subtitle={
                        webStack?.hostConnected
                          ? t('xwhmSecurity.webServer.connectedHostPackageManager')
                          : t('xwhmSecurity.webServer.previewModeHostAgentDisconnected')
                      }
                      actions={
                        <StatusBadge
                          tone={webStack?.hostConnected ? 'ok' : 'warn'}
                          label={
                            webStack?.hostConnected
                              ? t('xwhmSecurity.webServer.hostConnected')
                              : t('xwhmSecurity.webServer.localPreview')
                          }
                        />
                      }
                    />
                    <CardBody>
                      <div className="ds-form">
                        <LiveFormNotice form={stackForm} />
                        <Field label={t('xwhmSecurity.webServer.stackProfile')} className="sm:max-w-md">
                          {({ id }) => (
                            <Select
                              id={id}
                              value={selectedProfileId}
                              onValueChange={(nextId) => {
                                setSelectedProfileId(nextId)
                                const prof = webStack?.profiles?.find((p) => p.id === nextId)
                                if (prof) {
                                  setSelectedModules([...prof.modules])
                                  setSelectedPhp([...prof.phpVersions])
                                }
                              }}
                              options={(webStack?.profiles ?? []).map((p) => ({
                                value: p.id,
                                label: p.name,
                              }))}
                            />
                          )}
                        </Field>

                        {activeProfile && (
                          <p className="text-[13px] leading-[20px] text-text-2">{activeProfile.summary}</p>
                        )}

                        {webStack?.availablePhpVersions && (
                          <div className="space-y-2">
                            <span className="block text-[14px] leading-[22px] font-medium text-text">
                              {t('xwhmSecurity.webServer.phpVersions')}
                            </span>
                            <div className="flex flex-wrap gap-2">
                              {webStack.availablePhpVersions.map((ver) => {
                                const checked = selectedPhp.includes(ver)
                                return (
                                  <Button
                                    key={ver}
                                    variant={checked ? 'primary' : 'secondary'}
                                    size="sm"
                                    aria-pressed={checked}
                                    onClick={() =>
                                      setSelectedPhp((prev) =>
                                        prev.includes(ver)
                                          ? prev.length > 1
                                            ? prev.filter((item) => item !== ver)
                                            : prev
                                          : [...prev, ver],
                                      )
                                    }
                                  >
                                    <Bdi>{`PHP ${ver}`}</Bdi>
                                  </Button>
                                )
                              })}
                            </div>
                          </div>
                        )}

                        {webStack?.availableModules && (
                          <div className="space-y-2">
                            <span className="block text-[14px] leading-[22px] font-medium text-text">
                              {t('xwhmSecurity.webServer.apacheModules')}
                            </span>
                            <div className="flex flex-wrap gap-2">
                              {webStack.availableModules.map((mod) => {
                                const checked = selectedModules.includes(mod)
                                return (
                                  <Button
                                    key={mod}
                                    variant={checked ? 'primary' : 'secondary'}
                                    size="sm"
                                    aria-pressed={checked}
                                    onClick={() =>
                                      setSelectedModules((prev) =>
                                        prev.includes(mod) ? prev.filter((item) => item !== mod) : [...prev, mod],
                                      )
                                    }
                                  >
                                    <Bdi>{mod}</Bdi>
                                  </Button>
                                )
                              })}
                            </div>
                          </div>
                        )}

                        {ols?.observedAt && (
                          <p className="text-[12px] text-muted" data-ds-ts="true">
                            {t('xwhmSecurity.webServer.lastObserved')} <Bdi>{formatTs(ols.observedAt)}</Bdi>
                          </p>
                        )}
                      </div>
                    </CardBody>
                    <CardFooter>
                      <Button
                        variant="secondary"
                        leadingIcon={<Eye className="size-4" aria-hidden="true" />}
                        loading={previewPending}
                        onClick={() => void handlePreviewStack()}
                      >
                        {t('xwhmSecurity.webServer.previewPlan')}
                      </Button>
                      <Button
                        variant="primary"
                        loading={saving}
                        disabled={!webStack?.hostConnected}
                        onClick={() => void handleApplyStack()}
                      >
                        {t('xwhmSecurity.webServer.applyStack')}
                      </Button>
                    </CardFooter>
                  </Card>
                </WithStatus>
              ),
            },
          ]}
        />
      )}
      <ConfirmDialog
        open={switchAsked}
        onOpenChange={setSwitchAsked}
        title={t('xwhmSecurity.webServer.switchOpenlitespeed')}
        description={t('xwhmSecurity.webServer.openlitespeedOpensProtectedFolders')}
        targetLabel={settingsResp?.settings?.hostname ?? ''}
        reversible
        destructive
        confirmLabel={t('xwhmSecurity.webServer.switchEngine')}
        onConfirm={handleSaveSettings}
      />
    </SecurityPageShell>
  )
}
