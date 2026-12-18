import { useMemo, useState } from 'react'
import { CheckCircle2, Eye, RefreshCw, Save } from 'lucide-react'
import {
  Bdi,
  Button,
  Card,
  CardBody,
  CardFooter,
  CardHeader,
  Field,
  Input,
  LiveFormNotice,
  Select,
  StatusBadge,
  Switch,
  Tabs,
  useToast,
} from '../../../components/index.ts'
import { apiGet, apiPost, apiPut } from '../../../lib/api-client.ts'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import { describeApiError, describeReconcile, useSecurityText } from './i18n.ts'
import { FactGrid, HostNoticeCard, SecurityPageShell } from './shared.tsx'
import type { WorkspacePageProps } from './types.ts'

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
  const { locale, text, formatTs, formatNum } = useSecurityText()
  const { pushToast } = useToast()

  const [tab, setTab] = useState<'engine' | 'directives' | 'stack'>('engine')
  const [saving, setSaving] = useState(false)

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

  const handleSaveSettings = async () => {
    if (!settingsResp?.settings) return
    const protocols: string[] = []
    if (tls12) protocols.push('TLSv1.2')
    if (tls13) protocols.push('TLSv1.3')
    if (protocols.length === 0) {
      pushToast({
        tone: 'bad',
        title: text('Select at least one TLS protocol', 'اختر بروتوكول TLS واحدًا على الأقل'),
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
        title: text('Web server configuration saved', 'تم حفظ إعدادات خادم الويب'),
        description: rec.label,
      })
      await loadData()
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: text('Save refused', 'تم رفض الحفظ'),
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
        title: text('Preview failed', 'فشلت المعاينة'),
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
        title: text('Web stack build queued', 'أُضيف بناء حزمة الويب إلى قائمة المهام'),
      })
      setPreviewResult(null)
      await loadData()
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: text('Apply failed', 'فشل التطبيق'),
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
        title: text('OpenLiteSpeed updated', 'تم تحديث OpenLiteSpeed'),
        description: action,
      })
      await loadData()
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: text('Action failed', 'فشل الإجراء'),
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
      primaryAction={{
        label: text('Review & apply', 'مراجعة وتطبيق'),
        icon: <Save className="size-4" aria-hidden="true" />,
        disabled: saving || !s,
        onClick: () => void handleSaveSettings(),
      }}
      secondaryActions={[
        {
          id: 'refresh',
          label: text('Refresh', 'تحديث'),
          icon: <RefreshCw className="size-4" aria-hidden="true" />,
          onSelect: () => void loadData(),
        },
      ]}
    >
      {!s ? (
        <HostNoticeCard
          title={text('Server setup incomplete', 'إعداد الخادم غير مكتمل')}
          message={text(
            'Complete initial server setup before tuning web server MPM and TLS directives.',
            'أكمل الإعداد الأولي للخادم قبل ضبط معالجات خادم الويب وإعدادات TLS.',
          )}
          onRefresh={() => void loadData()}
        />
      ) : (
        <Tabs
          value={tab}
          onValueChange={(next) => setTab(next as 'engine' | 'directives' | 'stack')}
          items={[
            {
              value: 'engine',
              label: text('Engine & workers', 'المحرك والعمليات'),
              content: (
                <div className="space-y-6">
                  <FactGrid
                    columns={4}
                    items={[
                      {
                        id: 'edge',
                        label: text('Edge reverse proxy', 'الوكيل العكسي'),
                        value: 'NGINX',
                        badge: { tone: 'ok', label: text('Active edge', 'نشط') },
                      },
                      {
                        id: 'backend',
                        label: text('Backend engine', 'محرك الخلفية'),
                        value: engine === 'openlitespeed' ? 'OpenLiteSpeed' : `Apache (${apacheMpm})`,
                      },
                      {
                        id: 'ports',
                        label: text('Loopback backend ports', 'منافذ الخلفية المحلية'),
                        value: `${formatNum(s.backendPort)} / ${formatNum(s.backendTlsPort)}`,
                        technical: true,
                      },
                      {
                        id: 'ols-state',
                        label: text('OpenLiteSpeed daemon', 'خدمة OpenLiteSpeed'),
                        value: ols?.installed
                          ? ols.active
                            ? text('Active', 'نشط')
                            : text('Inactive', 'متوقف')
                          : text('Not installed', 'غير مثبّت'),
                        badge: ols?.installed
                          ? { tone: ols.active ? 'ok' : 'warn', label: ols.state }
                          : { tone: 'neutral', label: text('Optional', 'اختياري') },
                      },
                    ]}
                  />

                  <div className="grid grid-cols-1 lg:grid-cols-2 gap-6">
                    <Card>
                      <CardHeader
                        title={text('Web backend & Apache MPM', 'محرك الويب ومعالج Apache MPM')}
                        subtitle={text(
                          'Configure the origin web engine and worker concurrency behind NGINX.',
                          'تهيئة محرك الويب الخلفي ومعالجة الطلبات خلف NGINX.',
                        )}
                      />
                      <CardBody>
                        <div className="ds-form">
                          <LiveFormNotice form={settingsForm} />
                          <Field
                            label={text('Origin web engine', 'محرك الويب الخلفي')}
                            hint={olsSwitchBlocked
                              ? text(
                                'OpenLiteSpeed is not installed on this server. Build the OpenLiteSpeed stack on the Web Stack tab first.',
                                'OpenLiteSpeed غير مثبّت على هذا الخادم. ابنِ حزمة OpenLiteSpeed من تبويب حزمة الويب أولًا.',
                              )
                              : undefined}
                          >
                            {({ id }) => (
                              <Select
                                id={id}
                                value={engine}
                                onValueChange={(v) => setEngine(v as 'apache' | 'openlitespeed')}
                                options={[
                                  { value: 'apache', label: 'Apache HTTP Server' },
                                  { value: 'openlitespeed', label: 'OpenLiteSpeed', disabled: olsSwitchBlocked },
                                ]}
                              />
                            )}
                          </Field>
                          <Field
                            label={text('Apache MPM', 'معالج Apache MPM')}
                            hint={text('mpm_itk enforces per-account Linux UID isolation.', 'يوفر mpm_itk عزلًا لكل حساب على مستوى النظام.')}
                          >
                            {({ id }) => (
                              <Select
                                id={id}
                                value={apacheMpm}
                                onValueChange={(v) => setApacheMpm(v as 'itk' | 'prefork' | 'event' | 'worker')}
                                disabled={engine !== 'apache'}
                                options={[
                                  { value: 'itk', label: text('mpm_itk (per-account isolation)', 'mpm_itk (عزل لكل حساب)') },
                                  { value: 'event', label: 'mpm_event' },
                                  { value: 'worker', label: 'mpm_worker' },
                                  { value: 'prefork', label: 'mpm_prefork' },
                                ]}
                              />
                            )}
                          </Field>
                          <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
                            <Field label={text('Max request workers', 'الحد الأقصى للعمليات')}>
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
                            <Field label={text('Server limit', 'حد الخادم')}>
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
                            {text('Restart OpenLiteSpeed', 'إعادة تشغيل OpenLiteSpeed')}
                          </Button>
                        </CardFooter>
                      )}
                    </Card>

                    <Card>
                      <CardHeader
                        title={text('NGINX edge tuning', 'ضبط حافة NGINX')}
                        subtitle={text(
                          'Edge worker processes, connections, and keepalive timeouts.',
                          'عمليات NGINX واتصالات الحافة ومهلة الإبقاء حيًا.',
                        )}
                      />
                      <CardBody>
                        <div className="ds-form">
                          <Field label={text('Worker processes', 'عمليات المعالجة')}>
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
                            <Field label={text('Worker connections', 'اتصالات كل عملية')}>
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
                            <Field label={text('Keepalive timeout (s)', 'مهلة الإبقاء (ثانية)')}>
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
                          <Switch
                            checked={multiAccept}
                            onCheckedChange={setMultiAccept}
                            label={text('Multi-accept connections', 'قبول الاتصالات المتعدد')}
                            description={text(
                              'Accept all queued new connections at once per worker event loop.',
                              'قبول جميع الاتصالات المنتظرة دفعة واحدة في كل دورة.',
                            )}
                          />
                        </div>
                      </CardBody>
                    </Card>
                  </div>
                </div>
              ),
            },
            {
              value: 'directives',
              label: text('HTTP, TLS & compression', 'بروتوكول HTTP وTLS والضغط'),
              content: (
                <Card>
                  <CardHeader
                    title={text('Global HTTP & TLS directives', 'توجيهات HTTP وTLS العامة')}
                    subtitle={text(
                      'Validated against nginx -t and apachectl -t before applying.',
                      'يتم التحقق من سلامة الصياغة عبر nginx -t وapachectl -t قبل التطبيق.',
                    )}
                  />
                  <CardBody>
                    <div className="grid grid-cols-1 md:grid-cols-2 gap-6">
                      <div className="ds-form">
                        <LiveFormNotice form={settingsForm} />
                        <Field label={text('Request timeout (seconds)', 'مهلة الطلب (بالثواني)')}>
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
                        <Field label={text('Maximum upload body (MiB)', 'الحد الأقصى لحجم الطلب (MiB)')}>
                          {({ id }) => (
                            <Input
                              id={id}
                              type="number"
                              value={clientMaxBodyMb}
                              onChange={(e) => setClientMaxBodyMb(e.target.value)}
                              technicalLtr
                            />
                          )}
                        </Field>
                        <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
                          <Field label={text('RLimit memory (MiB)', 'حد الذاكرة (MiB)')}>
                            {({ id }) => (
                              <Input
                                id={id}
                                type="number"
                                value={rlimitMemMb}
                                onChange={(e) => setRlimitMemMb(e.target.value)}
                                placeholder={text('Unset', 'غير محدد')}
                                technicalLtr
                              />
                            )}
                          </Field>
                          <Field label={text('RLimit CPU (seconds)', 'حد المعالج (ثانية)')}>
                            {({ id }) => (
                              <Input
                                id={id}
                                type="number"
                                value={rlimitCpuSec}
                                onChange={(e) => setRlimitCpuSec(e.target.value)}
                                placeholder={text('Unset', 'غير محدد')}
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
                          description={text('Standard compatibility with modern AEAD ciphers.', 'توافق قياسي مع خوارزميات التشفير الحديثة.')}
                        />
                        <Switch
                          checked={tls13}
                          onCheckedChange={setTls13}
                          label="TLS 1.3"
                          description={text('Low-latency modern TLS handshake.', 'مصافحة TLS حديثة منخفضة الكمون.')}
                        />
                        <Field label={text('TLS cipher suite', 'مجموعة تشفير TLS')}>
                          {({ id }) => (
                            <Input
                              id={id}
                              value={tlsCiphers}
                              onChange={(e) => setTlsCiphers(e.target.value)}
                              technicalLtr
                            />
                          )}
                        </Field>
                        <div className="grid grid-cols-1 sm:grid-cols-2 gap-4 items-end">
                          <Switch
                            checked={gzipEnabled}
                            onCheckedChange={setGzipEnabled}
                            label={text('Gzip compression', 'ضغط Gzip')}
                          />
                          <Field label={text('Compression level (1-9)', 'مستوى الضغط (1-9)')}>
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
                    </div>
                  </CardBody>
                  <CardFooter>
                    <Button
                      variant="primary"
                      loading={saving}
                      onClick={() => void handleSaveSettings()}
                    >
                      {text('Review & apply', 'مراجعة وتطبيق')}
                    </Button>
                  </CardFooter>
                </Card>
              ),
            },
            {
              value: 'stack',
              label: text('Stack builder', 'منشئ حزمة الويب'),
              content: (
                <Card>
                  <CardHeader
                    title={text('Web stack profile & modules', 'ملف حزمة الويب والوحدات')}
                    subtitle={
                      webStack?.hostConnected
                        ? text('Connected to host package manager.', 'متصل بمدير حزم المضيف.')
                        : text('Preview mode (host agent disconnected).', 'وضع المعاينة (وكيل المضيف غير متصل).')
                    }
                    actions={
                      <StatusBadge
                        tone={webStack?.hostConnected ? 'ok' : 'warn'}
                        label={
                          webStack?.hostConnected
                            ? text('Host connected', 'المضيف متصل')
                            : text('Local preview', 'معاينة محلية')
                        }
                      />
                    }
                  />
                  <CardBody>
                    <div className="ds-form">
                      <LiveFormNotice form={stackForm} />
                      <Field label={text('Stack profile', 'ملف الحزمة')}>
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
                            {text('PHP versions', 'إصدارات PHP')}
                          </span>
                          <div className="flex flex-wrap gap-2">
                            {webStack.availablePhpVersions.map((ver) => {
                              const checked = selectedPhp.includes(ver)
                              return (
                                <Button
                                  key={ver}
                                  variant={checked ? 'primary' : 'secondary'}
                                  size="sm"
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
                            {text('Apache modules', 'وحدات Apache')}
                          </span>
                          <div className="flex flex-wrap gap-2">
                            {webStack.availableModules.map((mod) => {
                              const checked = selectedModules.includes(mod)
                              return (
                                <Button
                                  key={mod}
                                  variant={checked ? 'primary' : 'secondary'}
                                  size="sm"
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

                      {previewResult && (
                        <div className="rounded-control border border-line bg-subtle p-4 space-y-2">
                          <div className="flex items-center gap-2 font-semibold text-text">
                            <CheckCircle2 className="size-4 text-ok" aria-hidden="true" />
                            <span>{text('Stack plan preview', 'معاينة خطة الحزمة')}</span>
                          </div>
                          {previewResult.summary && (
                            <p className="text-[13px] text-text-2">{previewResult.summary}</p>
                          )}
                          {previewResult.warnings && previewResult.warnings.length > 0 && (
                            <ul className="ps-5 text-[13px] text-warn">
                              {previewResult.warnings.map((w, i) => (
                                <li key={i}>{w}</li>
                              ))}
                            </ul>
                          )}
                        </div>
                      )}

                      {ols?.observedAt && (
                        <p className="text-[12px] text-muted" data-ds-ts="true">
                          {text('Last observed:', 'آخر رصد:')} <Bdi>{formatTs(ols.observedAt)}</Bdi>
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
                      {text('Preview plan', 'معاينة الخطة')}
                    </Button>
                    <Button
                      variant="primary"
                      loading={saving}
                      disabled={!webStack?.hostConnected}
                      onClick={() => void handleApplyStack()}
                    >
                      {text('Apply stack', 'تطبيق الحزمة')}
                    </Button>
                  </CardFooter>
                </Card>
              ),
            },
          ]}
        />
      )}
    </SecurityPageShell>
  )
}
