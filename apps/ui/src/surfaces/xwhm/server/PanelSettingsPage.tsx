import { RefreshCw, Save, Shield } from 'lucide-react'
import { useMemo, useState } from 'react'
import {
  Button,
  Card,
  CardBody,
  CardFooter,
  CardHeader,
  ErrorState,
  Field,
  Input,
  LiveFormNotice,
  LiveReadState,
  PageHeader,
  Skeleton,
  StatusBadge,
  Switch,
  Tabs,
  useToast,
} from '../../../components/index.ts'
import { apiGet, apiPut } from '../../../lib/api-client.ts'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import {
  bi,
  extractErrorInfo,
  formatTimestamp,
  parseCommaOrLineList,
  usePageIdentity,
  type WorkspacePageProps,
} from './shared.tsx'

interface PanelSettingsData {
  readonly offlineMode: boolean
  readonly offlineMessage: string
  readonly developerMode: boolean
  readonly reverseProxyAllowedHosts: readonly string[]
}

interface PanelSettingsResponse {
  readonly state: string
  readonly settings: PanelSettingsData
  readonly updatedAt: string | null
  readonly revision: string
}

interface PanelTlsResponse {
  readonly revision: string
  readonly saved: boolean
  readonly policy: {
    readonly protocols: readonly string[]
    readonly ciphers: string
  }
}

interface TweakSettingDef {
  readonly key: string
  readonly label?: string
  readonly description?: string
  readonly type?: string
}

interface TweakSettingsResponse {
  readonly state: string
  readonly revision: string
  readonly values: Record<string, unknown>
  readonly definitions?: readonly TweakSettingDef[] | Record<string, Omit<TweakSettingDef, 'key'>>
}

// Arabic for each tweak the server defines; English comes from the server's own definitions.
const TWEAK_AR: Record<string, { readonly label: string; readonly description: string }> = {
  'security.apiShell': {
    label: 'مستكشف واجهة API',
    description: 'عند الإيقاف يُرفض مستكشف واجهة API للمدير ولكل مالك حساب.',
  },
  'sql.autotuneLimits': {
    label: 'ضبط open_files_limit و max_allowed_packet',
    description: 'يكتب قيم الخادم لعدد الملفات المفتوحة وأكبر حزمة في ملف إعداد MariaDB الخاص بـ xPanel.',
  },
  'sql.innodbBufferPoolByRam': {
    label: 'تحديد حجم InnoDB buffer pool من ذاكرة الخادم',
    description: 'يضبط innodb_buffer_pool_size على ربع ذاكرة الخادم، وبحد أدنى 128 MiB. الإيقاف يُبقي القيمة الافتراضية لـ MariaDB.',
  },
  'sql.longQueryTime': {
    label: 'حد الاستعلام البطيء (بالثواني)',
    description: 'يُسجَّل كل استعلام يستغرق هذه المدة أو أكثر ما دام تسجيل الاستعلامات البطيئة مفعّلًا.',
  },
  'sql.slowQueryLog': {
    label: 'تسجيل الاستعلامات البطيئة',
    description: 'يكتب الاستعلامات التي تتجاوز الحد في سجل الاستعلامات البطيئة لـ MariaDB.',
  },
}

const TLS_DEFAULTS = { tls12: true, tls13: true, ciphers: 'HIGH:!aNULL:!MD5' }

export default function PanelSettingsPage(props: WorkspacePageProps) {
  const { locale, t, pageTitle, breadcrumbs, capabilityState } = usePageIdentity(props)
  const { pushToast } = useToast()

  const { data, loading, error: loadError, reload: loadAll } = useLiveResource(async (signal) => {
    const [panelRes, tlsRes, tweakRes] = await Promise.allSettled([
      apiGet<PanelSettingsResponse>('/api/server/panel/settings', { signal }),
      apiGet<PanelTlsResponse>('/api/server/panel-tls', { signal }),
      apiGet<TweakSettingsResponse>('/api/server/tweak-settings', { signal }),
    ])
    if (panelRes.status === 'rejected') throw panelRes.reason
    return {
      panelData: panelRes.value,
      tlsData: tlsRes.status === 'fulfilled' ? tlsRes.value : null,
      tlsFailure: tlsRes.status === 'rejected' ? (tlsRes.reason as unknown) : null,
      tweakData: tweakRes.status === 'fulfilled' ? tweakRes.value : null,
      tweakFailure: tweakRes.status === 'rejected' ? (tweakRes.reason as unknown) : null,
    }
  })
  const panelData = data?.panelData ?? null
  const tlsData = data?.tlsData ?? null
  const tweakData = data?.tweakData ?? null
  const error = loadError ? extractErrorInfo(loadError, locale) : null
  const tlsError = data?.tlsFailure ? extractErrorInfo(data.tlsFailure, locale) : null
  const tweakError = data?.tweakFailure ? extractErrorInfo(data.tweakFailure, locale) : null

  const savedPanel = useMemo(
    () =>
      panelData
        ? {
            offlineMode: panelData.settings.offlineMode,
            offlineMessage: panelData.settings.offlineMessage,
            developerMode: panelData.settings.developerMode,
            proxyHostsText: panelData.settings.reverseProxyAllowedHosts.join('\n'),
            revision: panelData.revision,
          }
        : null,
    [panelData],
  )
  const panelForm = useLiveForm(savedPanel, {
    offlineMode: false,
    offlineMessage: '',
    developerMode: false,
    proxyHostsText: '',
    revision: '',
  })
  const { offlineMode, offlineMessage, developerMode, proxyHostsText } = panelForm.values
  const setOfflineMode = (value: boolean) => panelForm.set('offlineMode', value)
  const setOfflineMessage = (value: string) => panelForm.set('offlineMessage', value)
  const setDeveloperMode = (value: boolean) => panelForm.set('developerMode', value)
  const setProxyHostsText = (value: string) => panelForm.set('proxyHostsText', value)

  const savedTls = useMemo(
    () =>
      tlsData
        ? tlsData.policy
          ? {
              tls12: tlsData.policy.protocols.includes('TLSv1.2'),
              tls13: tlsData.policy.protocols.includes('TLSv1.3'),
              ciphers: tlsData.policy.ciphers,
              revision: tlsData.revision,
            }
          : { ...TLS_DEFAULTS, revision: tlsData.revision }
        : null,
    [tlsData],
  )
  const tlsForm = useLiveForm(savedTls, { ...TLS_DEFAULTS, revision: '' })
  const { tls12, tls13, ciphers } = tlsForm.values
  const setTls12 = (value: boolean) => tlsForm.set('tls12', value)
  const setTls13 = (value: boolean) => tlsForm.set('tls13', value)
  const setCiphers = (value: string) => tlsForm.set('ciphers', value)

  const savedTweaks = useMemo(
    () => (tweakData ? { tweakValues: { ...(tweakData.values ?? {}) }, revision: tweakData.revision } : null),
    [tweakData],
  )
  const tweakForm = useLiveForm(savedTweaks, { tweakValues: {} as Record<string, unknown>, revision: '' })
  const { tweakValues } = tweakForm.values
  const setTweakValues = (update: (prev: Record<string, unknown>) => Record<string, unknown>) =>
    tweakForm.setValues((current) => ({ ...current, tweakValues: update(current.tweakValues) }))

  const [savingPanel, setSavingPanel] = useState(false)
  const [savingTls, setSavingTls] = useState(false)
  const [savingTweaks, setSavingTweaks] = useState(false)

  const handleSavePanel = async () => {
    if (!panelData) return
    setSavingPanel(true)
    try {
      await apiPut<PanelSettingsResponse>('/api/server/panel/settings', {
        offlineMode,
        offlineMessage: offlineMessage.trim(),
        developerMode,
        reverseProxyAllowedHosts: parseCommaOrLineList(proxyHostsText),
        expectedRevision: panelForm.values.revision,
      })
      panelForm.markSaved()
      await loadAll()
      pushToast({
        tone: 'ok',
        title: bi(locale, 'Panel settings saved', 'تم حفظ إعدادات اللوحة'),
      })
    } catch (err) {
      const parsed = extractErrorInfo(err, locale)
      pushToast({
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
        title: bi(locale, 'Failed to save panel settings', 'تعذر حفظ إعدادات اللوحة'),
        description: parsed.message,
      })
    } finally {
      setSavingPanel(false)
    }
  }

  const handleSaveTls = async () => {
    if (!tlsData) return
    const protocols: string[] = []
    if (tls12) protocols.push('TLSv1.2')
    if (tls13) protocols.push('TLSv1.3')
    if (protocols.length === 0) {
      pushToast({
        tone: 'bad',
        title: bi(locale, 'Enable at least one TLS protocol', 'يجب تفعيل بروتوكول TLS واحد على الأقل'),
      })
      return
    }
    setSavingTls(true)
    try {
      await apiPut<PanelTlsResponse>('/api/server/panel-tls', {
        protocols,
        ciphers: ciphers.trim(),
        expectedRevision: tlsForm.values.revision,
      })
      tlsForm.markSaved()
      await loadAll()
      pushToast({
        tone: 'ok',
        title: bi(locale, 'Panel TLS policy saved', 'تم حفظ سياسة TLS للوحة'),
      })
    } catch (err) {
      const parsed = extractErrorInfo(err, locale)
      pushToast({
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
        title: bi(locale, 'Failed to save TLS policy', 'تعذر حفظ سياسة TLS'),
        description: parsed.message,
      })
    } finally {
      setSavingTls(false)
    }
  }

  const handleSaveTweaks = async () => {
    if (!tweakData) return
    setSavingTweaks(true)
    try {
      await apiPut<TweakSettingsResponse>('/api/server/tweak-settings', {
        values: tweakValues,
        expectedRevision: tweakForm.values.revision,
      })
      tweakForm.markSaved()
      await loadAll()
      pushToast({
        tone: 'ok',
        title: bi(locale, 'System tweak settings saved', 'تم حفظ إعدادات الضبط المتقدمة'),
      })
    } catch (err) {
      const parsed = extractErrorInfo(err, locale)
      pushToast({
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
        title: bi(locale, 'Failed to save tweak settings', 'تعذر حفظ إعدادات الضبط'),
        description: parsed.message,
      })
    } finally {
      setSavingTweaks(false)
    }
  }

  const tweakEntries = Object.entries(tweakValues)
  const tweakDefs = Array.isArray(tweakData?.definitions)
    ? Object.fromEntries((tweakData.definitions as readonly TweakSettingDef[]).map((d) => [d.key, d]))
    : ((tweakData?.definitions ?? {}) as Record<string, Omit<TweakSettingDef, 'key'>>)
  const tweakText = (key: string) => {
    const def = tweakDefs[key]
    const ar = TWEAK_AR[key]
    return {
      label: (locale === 'ar' ? ar?.label : undefined) ?? def?.label ?? key,
      description: (locale === 'ar' ? ar?.description : undefined) ?? def?.description,
    }
  }

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state={capabilityState} />}
        primaryAction={{
          label: bi(locale, 'Save panel settings', 'حفظ إعدادات اللوحة'),
          icon: <Save className="size-4" />,
          onClick: () => void handleSavePanel(),
          disabled: loading || savingPanel || !panelData,
        }}
        secondaryActions={[
          {
            id: 'refresh',
            label: t('common.refresh'),
            icon: <RefreshCw className="size-4" />,
            onSelect: () => void loadAll(),
          },
        ]}
      />

      {loading ? (
        <Skeleton heightClass="h-60" />
      ) : error ? (
        <ErrorState
          message={error.message}
          unknownOutcome={error.unknownOutcome}
          onRetry={() => void loadAll()}
        />
      ) : (
        <Tabs
          defaultValue="general"
          items={[
            {
              value: 'general',
              label: bi(locale, 'General & runtime', 'الإعدادات العامة والتشغيل'),
              content: (
                <Card>
                  <CardHeader
                    title={bi(locale, 'Control panel behavior', 'سلوك لوحة التحكم')}
                    subtitle={bi(
                      locale,
                      `Last updated: ${formatTimestamp(panelData?.updatedAt, locale)}`,
                      `آخر تحديث: ${formatTimestamp(panelData?.updatedAt, locale)}`,
                    )}
                    actions={
                      <StatusBadge
                        tone={offlineMode ? 'warn' : 'ok'}
                        label={offlineMode ? bi(locale, 'Maintenance mode', 'وضع الصيانة') : bi(locale, 'Online', 'متاح')}
                      />
                    }
                  />
                  <CardBody className="ds-form">
                    <LiveFormNotice form={panelForm} />
                    <Switch
                      checked={offlineMode}
                      onCheckedChange={setOfflineMode}
                      label={bi(locale, 'Offline maintenance mode', 'وضع الصيانة دون اتصال')}
                      description={bi(
                        locale,
                        'Display a maintenance notice to user and webmail sessions while administrators remain active.',
                        'يعرض إشعار صيانة لجلسات المستخدمين والبريد مع بقاء جلسات المسؤول نشطة.',
                      )}
                    />

                    <Field label={bi(locale, 'Maintenance notice message', 'رسالة إشعار الصيانة')}>
                      {({ id }) => (
                        <Input
                          id={id}
                          value={offlineMessage}
                          onChange={(e) => setOfflineMessage(e.target.value)}
                        />
                      )}
                    </Field>

                    <Switch
                      checked={developerMode}
                      onCheckedChange={setDeveloperMode}
                      label={bi(locale, 'Developer mode', 'وضع المطوّر')}
                      description={bi(
                        locale,
                        'Panel answers carry a Server-Timing header, so the browser network panel shows the time spent on each request.',
                        'تحمل ردود اللوحة ترويسة Server-Timing، فتعرض أدوات الشبكة في المتصفح الوقت المستغرق لكل طلب.',
                      )}
                    />

                    <Field
                      label={bi(locale, 'Remote hosts sites may proxy to (one per line)', 'الخوادم البعيدة المسموح للمواقع بالتوجيه إليها (واحد في كل سطر)')}
                      hint={bi(
                        locale,
                        'IP addresses or host names an account owner may use as a reverse proxy target. Empty keeps every proxy on this server. A host name also needs saved DNS resolvers.',
                        'عناوين IP أو أسماء خوادم يمكن لصاحب الحساب توجيه موقعه إليها. اتركها فارغة لإبقاء كل توجيه على هذا الخادم. يحتاج اسم الخادم أيضاً إلى خوادم DNS محفوظة.',
                      )}
                    >
                      {({ id }) => (
                        <textarea
                          id={id}
                          rows={4}
                          dir="ltr"
                          value={proxyHostsText}
                          onChange={(e) => setProxyHostsText(e.target.value)}
                          className="ds-input font-mono"
                        />
                      )}
                    </Field>
                  </CardBody>
                  <CardFooter>
                    <Button
                      variant="primary"
                      leadingIcon={<Save className="size-4" />}
                      loading={savingPanel}
                      onClick={() => void handleSavePanel()}
                    >
                      {bi(locale, 'Save panel settings', 'حفظ إعدادات اللوحة')}
                    </Button>
                  </CardFooter>
                </Card>
              ),
            },
            {
              value: 'tls',
              label: bi(locale, 'Panel TLS policy', 'سياسة TLS للوحة'),
              content: (
                <Card>
                  <CardHeader
                    title={bi(locale, 'Control plane TLS protocols & ciphers', 'بروتوكولات وتشفير TLS للوحة')}
                    actions={<Shield className="size-4 text-text-2" />}
                  />
                  <CardBody className="ds-form">
                    <LiveFormNotice form={tlsForm} />
                    {tlsError ? (
                      <ErrorState
                        tone="warn"
                        title={t('states.partialDataTitle')}
                        message={tlsError.message}
                        unknownOutcome={tlsError.unknownOutcome}
                        onRetry={() => void loadAll()}
                      />
                    ) : (
                      <>
                        <Switch
                          checked={tls12}
                          onCheckedChange={setTls12}
                          label="TLSv1.2"
                        />
                        <Switch
                          checked={tls13}
                          onCheckedChange={setTls13}
                          label="TLSv1.3"
                        />
                        <Field
                          label={bi(locale, 'OpenSSL cipher list', 'قائمة تشفير OpenSSL')}
                          hint={bi(locale, 'Example: HIGH:!aNULL:!MD5', 'مثال: HIGH:!aNULL:!MD5')}
                        >
                          {({ id }) => (
                            <Input
                              id={id}
                              technicalLtr
                              value={ciphers}
                              onChange={(e) => setCiphers(e.target.value)}
                            />
                          )}
                        </Field>
                      </>
                    )}
                  </CardBody>
                  <CardFooter>
                    <Button
                      variant="primary"
                      leadingIcon={<Save className="size-4" />}
                      loading={savingTls}
                      disabled={!tlsData}
                      onClick={() => void handleSaveTls()}
                    >
                      {bi(locale, 'Save TLS policy', 'حفظ سياسة TLS')}
                    </Button>
                  </CardFooter>
                </Card>
              ),
            },
            {
              value: 'tweaks',
              label: bi(locale, 'System tweak settings', 'إعدادات الضبط'),
              content: (
                <Card>
                  <CardHeader
                    title={bi(locale, 'Server & panel tweak parameters', 'معاملات الضبط المتقدمة')}
                    subtitle={bi(
                      locale,
                      'Tune panel session limits, mailbox behavior, and resource defaults.',
                      'اضبط حدود الجلسات وسلوك البريد والإعدادات الافتراضية للموارد.',
                    )}
                  />
                  <CardBody className="ds-form">
                    <LiveFormNotice form={tweakForm} />
                    {tweakError ? (
                      <ErrorState
                        tone="warn"
                        title={t('states.partialDataTitle')}
                        message={tweakError.message}
                        unknownOutcome={tweakError.unknownOutcome}
                        onRetry={() => void loadAll()}
                      />
                    ) : tweakEntries.length === 0 ? (
                      <p className="text-[14px] text-text-2">
                        {bi(locale, 'No adjustable tweak entries returned.', 'لم يتم إرجاع معاملات ضبط قابلة للتعديل.')}
                      </p>
                    ) : (
                      tweakEntries.map(([key, val]) => {
                        if (typeof val === 'boolean') {
                          return (
                            <Switch
                              key={key}
                              checked={val}
                              onCheckedChange={(checked) =>
                                setTweakValues((prev) => ({ ...prev, [key]: checked }))
                              }
                              label={tweakText(key).label}
                              description={tweakText(key).description}
                            />
                          )
                        }
                        return (
                          <Field key={key} label={tweakText(key).label} hint={tweakText(key).description}>
                            {({ id }) => (
                              <Input
                                id={id}
                                technicalLtr
                                type={typeof val === 'number' ? 'number' : 'text'}
                                value={String(val ?? '')}
                                onChange={(e) => {
                                  const raw = e.target.value
                                  setTweakValues((prev) => ({
                                    ...prev,
                                    [key]: typeof val === 'number' ? Number(raw || 0) : raw,
                                  }))
                                }}
                              />
                            )}
                          </Field>
                        )
                      })
                    )}
                  </CardBody>
                  <CardFooter>
                    <Button
                      variant="primary"
                      leadingIcon={<Save className="size-4" />}
                      loading={savingTweaks}
                      disabled={!tweakData || tweakEntries.length === 0}
                      onClick={() => void handleSaveTweaks()}
                    >
                      {bi(locale, 'Save tweak settings', 'حفظ إعدادات الضبط')}
                    </Button>
                  </CardFooter>
                </Card>
              ),
            },
          ]}
        />
      )}
    </div>
  )
}
