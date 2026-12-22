import { CheckCircle2, RefreshCw, Save } from 'lucide-react'
import { useMemo, useState } from 'react'
import {
  Bdi,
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
  Select,
  Skeleton,
  StatStrip,
  StatusBadge,
  Tabs,
  useToast,
} from '../../../components/index.ts'
import { apiGet, apiPost, apiPut } from '../../../lib/api-client.ts'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import { reasonLabel, stateLabel } from '../../../lib/state-labels.ts'
import {
  bi,
  extractErrorInfo,
  formatReconcileSummary,
  parseCommaOrLineList,
  usePageIdentity,
  type WorkspacePageProps,
} from './shared.tsx'
import { HostsFileList, RamDiskList, SwapCard, TimeZoneCard } from './LinuxTools.tsx'

interface ServerSettingsPayload {
  readonly hostname: string
  readonly nameservers: readonly string[]
  readonly adminEmail: string
  readonly engine: 'apache' | 'openlitespeed'
  readonly apacheMpm: 'itk' | 'prefork'
  readonly panelPort: number
  readonly sshPort: number
  readonly nginx?: Record<string, unknown>
  readonly apache?: Record<string, unknown>
  readonly backendPort?: number
  readonly backendTlsPort?: number
}

interface SetupWizardResponse {
  readonly setupComplete: boolean
  readonly settings: ServerSettingsPayload | null
  readonly quotaInitialized: boolean
  readonly quotaInitialization?: { readonly status: string; readonly filesystem?: string; readonly reason?: string | null }
}

export default function SetupServerPage(props: WorkspacePageProps) {
  const { locale, t, pageTitle, breadcrumbs, capabilityState } = usePageIdentity(props)
  const { pushToast } = useToast()

  const { data, loading, error: loadError, reload: loadAll } = useLiveResource(async (signal) => {
    const [settingsRes, resolversRes, wizardRes, networkRes] = await Promise.allSettled([
      apiGet<{ settings: ServerSettingsPayload | null; setupComplete: boolean }>('/api/server/settings', { signal }),
      apiGet<{ revision: string; resolvers: readonly string[] | null }>('/api/server/resolvers', { signal }),
      apiGet<SetupWizardResponse>('/api/setup/wizard', { signal }),
      // The resolvers this server uses now, shown while xPanel does not manage them yet.
      apiGet<{ resolvers?: { state: string; value: readonly string[] } }>('/api/server/server-observation/network', { signal }),
    ])
    if (settingsRes.status === 'rejected') throw settingsRes.reason
    if (resolversRes.status === 'rejected') throw resolversRes.reason
    const network = networkRes.status === 'fulfilled' ? networkRes.value : null
    return {
      settings: settingsRes.value.settings,
      resolvers: resolversRes.value,
      wizardInfo: wizardRes.status === 'fulfilled' ? wizardRes.value : null,
      wizardFailure: wizardRes.status === 'rejected' ? (wizardRes.reason as unknown) : null,
      hostResolvers: network?.resolvers?.state === 'read' ? network.resolvers.value : null,
      hostResolversFailure: networkRes.status === 'rejected' ? (networkRes.reason as unknown) : null,
    }
  })
  const settings = data?.settings ?? null
  const wizardInfo = data?.wizardInfo ?? null
  const error = loadError ? extractErrorInfo(loadError, locale) : null
  const wizardError = data?.wizardFailure ? extractErrorInfo(data.wizardFailure, locale) : null
  // The host's own resolvers only fill the form while xPanel does not manage them yet.
  const hostResolversError = data?.hostResolversFailure && data.resolvers.resolvers === null
    ? extractErrorInfo(data.hostResolversFailure, locale)
    : null

  const savedSettings = useMemo(
    () =>
      settings
        ? {
            hostname: settings.hostname,
            nameserversText: settings.nameservers.join('\n'),
            adminEmail: settings.adminEmail,
            engine: settings.engine,
          }
        : null,
    [settings],
  )
  const settingsForm = useLiveForm(savedSettings, {
    hostname: '',
    nameserversText: '',
    adminEmail: '',
    engine: 'apache' as 'apache' | 'openlitespeed',
  })
  const { hostname, nameserversText, adminEmail, engine } = settingsForm.values
  const setHostname = (value: string) => settingsForm.set('hostname', value)
  const setNameserversText = (value: string) => settingsForm.set('nameserversText', value)
  const setAdminEmail = (value: string) => settingsForm.set('adminEmail', value)
  const setEngine = (value: 'apache' | 'openlitespeed') => settingsForm.set('engine', value)

  const savedResolvers = useMemo(
    () =>
      data
        ? { resolversText: (data.resolvers.resolvers ?? data.hostResolvers ?? []).join('\n'), revision: data.resolvers.revision }
        : null,
    [data],
  )
  const resolversForm = useLiveForm(savedResolvers, { resolversText: '', revision: '' })
  const { resolversText } = resolversForm.values
  const setResolversText = (value: string) => resolversForm.set('resolversText', value)
  const [savingSettings, setSavingSettings] = useState(false)
  const [savingHostname, setSavingHostname] = useState(false)
  const [savingResolvers, setSavingResolvers] = useState(false)
  const [initQuotasPending, setInitQuotasPending] = useState(false)

  const handleSaveSettings = async () => {
    if (!settings) return
    setSavingSettings(true)
    try {
      const res = await apiPut<{ settings: ServerSettingsPayload; reconcile: Record<string, unknown> | null }>('/api/server/settings', {
        ...settings,
        hostname: hostname.trim(),
        nameservers: parseCommaOrLineList(nameserversText),
        adminEmail: adminEmail.trim(),
        engine,
      })
      settingsForm.markSaved()
      pushToast({
        title: bi(locale, 'Server settings saved', 'تم حفظ إعدادات الخادم'),
        description: formatReconcileSummary(res.reconcile, locale) ?? undefined,
        tone: 'ok',
      })
      await loadAll()
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      pushToast({ title: t('states.errorDefaultTitle'), description: info.message, tone: info.unknownOutcome ? 'warn' : 'bad' })
    } finally {
      setSavingSettings(false)
    }
  }

  const handleApplyHostname = async () => {
    setSavingHostname(true)
    try {
      const res = await apiPost<{
        hostname: string
        application: { nativeApplied: boolean; kernelHostname: string | null }
      }>('/api/server/hostname', { hostname: hostname.trim() })
      pushToast({
        title: bi(locale, 'Hostname updated', 'تم تحديث اسم المضيف'),
        description: res.application.nativeApplied
          ? bi(locale, `Kernel hostname: ${res.application.kernelHostname}`, `اسم مضيف النواة: ${res.application.kernelHostname}`)
          : bi(locale, 'Saved in configuration; host kernel sync pending.', 'تم الحفظ في الإعدادات؛ بانتظار المزامنة مع الخادم.'),
        tone: res.application.nativeApplied ? 'ok' : 'warn',
      })
      await loadAll()
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      pushToast({ title: t('states.errorDefaultTitle'), description: info.message, tone: 'bad' })
    } finally {
      setSavingHostname(false)
    }
  }

  const handleSaveResolvers = async () => {
    setSavingResolvers(true)
    try {
      const res = await apiPut<{ revision: string; resolvers: readonly string[]; applied: boolean | null; refused: string | null }>(
        '/api/server/resolvers',
        {
          resolvers: parseCommaOrLineList(resolversText),
          expectedRevision: resolversForm.values.revision,
        },
      )
      resolversForm.markSaved()
      pushToast({
        title: bi(locale, 'DNS resolvers saved', 'تم حفظ محللات DNS'),
        description: res.refused ?? (res.applied ? bi(locale, 'Applied to host', 'تم التطبيق على الخادم') : undefined),
        tone: res.refused ? 'warn' : 'ok',
      })
      await loadAll()
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      pushToast({ title: t('states.errorDefaultTitle'), description: info.message, tone: 'bad' })
    } finally {
      setSavingResolvers(false)
    }
  }

  const handleInitQuotas = async () => {
    setInitQuotasPending(true)
    try {
      await apiPost('/api/server/quotas/init', { filesystem: '/home' })
      pushToast({ title: bi(locale, 'Quota check completed', 'اكتمل فحص الحصص'), tone: 'ok' })
      await loadAll()
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      pushToast({ title: t('states.errorDefaultTitle'), description: info.message, tone: 'warn' })
    } finally {
      setInitQuotasPending(false)
    }
  }

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state={capabilityState} />}
        primaryAction={{
          label: bi(locale, 'Review & apply', 'مراجعة وتطبيق'),
          icon: <Save className="size-4" />,
          disabled: loading || savingSettings || !settings,
          onClick: () => {
            void handleSaveSettings()
          },
        }}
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
        <div className="space-y-4">
          <Skeleton heightClass="h-28" />
          <Skeleton heightClass="h-64" />
        </div>
      ) : (
        <div data-ds-dashboard="true" className="space-y-6">
          <StatStrip
            items={[
              {
                id: 'setup-complete',
                label: bi(locale, 'Setup status', 'حالة الإعداد'),
                value: !wizardInfo ? t('states.unavailable') : wizardInfo.setupComplete ? bi(locale, 'Completed', 'مكتمل') : bi(locale, 'Pending', 'معلق'),
                badge: wizardInfo
                  ? { tone: wizardInfo.setupComplete ? 'ok' : 'warn', label: wizardInfo.setupComplete ? bi(locale, 'Ready', 'جاهز') : bi(locale, 'Setup', 'الإعداد') }
                  : undefined,
              },
              {
                id: 'hostname',
                label: bi(locale, 'Hostname', 'اسم المضيف'),
                value: <Bdi>{settings?.hostname ?? '—'}</Bdi>,
              },
              {
                id: 'engine',
                label: bi(locale, 'Web engine', 'محرك الويب'),
                value: <Bdi>{settings?.engine ?? '—'}</Bdi>,
              },
              {
                id: 'quotas',
                label: bi(locale, 'Filesystem quotas', 'حصص القرص'),
                value: !wizardInfo ? t('states.unavailable') : wizardInfo.quotaInitialized ? t('states.verified') : t('states.hostGated'),
                badge: wizardInfo
                  ? {
                      tone: wizardInfo.quotaInitialized ? 'ok' : 'warn',
                      label: stateLabel(locale, wizardInfo.quotaInitialization?.status ?? 'unchecked'),
                    }
                  : undefined,
              },
            ]}
          />

          <div className="grid grid-cols-1 lg:grid-cols-12 gap-6 items-start">
            <Card className="lg:col-span-7">
              <CardHeader
                title={bi(locale, 'Hostname, nameservers & contact', 'اسم المضيف وخوادم الأسماء والبريد')}
              />
              <CardBody className="ds-form">
                <LiveFormNotice form={settingsForm} />
                <Field label={bi(locale, 'Server hostname (FQDN)', 'اسم مضيف الخادم (FQDN)')} required>
                  {({ id }) => (
                    <div className="flex flex-wrap gap-2">
                      <Input id={id} className="flex-1 min-w-[200px]" technicalLtr value={hostname} onChange={(e) => setHostname(e.target.value)} />
                      <Button variant="secondary" loading={savingHostname} onClick={() => void handleApplyHostname()}>
                        {bi(locale, 'Set hostname', 'تعيين الاسم')}
                      </Button>
                    </div>
                  )}
                </Field>

                <Field label={bi(locale, 'Administrator email', 'بريد المسؤول')} required>
                  {({ id }) => <Input id={id} type="email" technicalLtr value={adminEmail} onChange={(e) => setAdminEmail(e.target.value)} />}
                </Field>

                <Field
                  label={bi(locale, 'Default nameservers (one per line)', 'خوادم الأسماء الافتراضية (واحد لكل سطر)')}
                  required
                >
                  {({ id }) => (
                    <textarea
                      id={id}
                      rows={3}
                      dir="ltr"
                      value={nameserversText}
                      onChange={(e) => setNameserversText(e.target.value)}
                      className="ds-input font-mono"
                    />
                  )}
                </Field>

                <Field label={bi(locale, 'Web backend engine', 'محرك الويب الخلفي')}>
                  {({ id }) => (
                    <Select
                      id={id}
                      value={engine}
                      onValueChange={(v) => setEngine(v as 'apache' | 'openlitespeed')}
                      options={[
                        { value: 'apache', label: 'Nginx + Apache (mpm_itk)' },
                        { value: 'openlitespeed', label: 'Nginx + OpenLiteSpeed' },
                      ]}
                    />
                  )}
                </Field>
              </CardBody>
              <CardFooter>
                <Button variant="primary" loading={savingSettings} onClick={() => void handleSaveSettings()}>
                  {bi(locale, 'Save server settings', 'حفظ إعدادات الخادم')}
                </Button>
              </CardFooter>
            </Card>

            <div className="lg:col-span-5 space-y-6">
              <Card>
                <CardHeader title={bi(locale, 'DNS resolvers (/etc/resolv.conf)', 'محللات DNS')} />
                <CardBody className="ds-form">
                  <LiveFormNotice form={resolversForm} />
                  {hostResolversError && (
                    <ErrorState
                      tone="warn"
                      title={t('states.partialDataTitle')}
                      message={hostResolversError.message}
                      unknownOutcome={hostResolversError.unknownOutcome}
                      onRetry={() => void loadAll()}
                    />
                  )}
                  <Field
                    label={bi(locale, 'Resolver IP addresses (one per line)', 'عناوين IP للمحللات (واحد لكل سطر)')}
                    hint={data && data.resolvers.resolvers === null && data.hostResolvers
                      ? bi(locale, 'In use on this server now. xPanel manages them once you save.', 'المستخدمة على الخادم حاليًا. يديرها xPanel بعد الحفظ.')
                      : undefined}
                  >
                    {({ id }) => (
                      <textarea
                        id={id}
                        rows={4}
                        dir="ltr"
                        value={resolversText}
                        onChange={(e) => setResolversText(e.target.value)}
                        className="ds-input font-mono"
                      />
                    )}
                  </Field>
                </CardBody>
                <CardFooter>
                  <Button variant="primary" loading={savingResolvers} onClick={() => void handleSaveResolvers()}>
                    {bi(locale, 'Save resolvers', 'حفظ المحللات')}
                  </Button>
                </CardFooter>
              </Card>

              <Card>
                <CardHeader title={bi(locale, 'Filesystem quotas', 'حصص نظام الملفات')} />
                <CardBody className="space-y-3">
                  {wizardError ? (
                    <ErrorState
                      tone="warn"
                      title={t('states.partialDataTitle')}
                      message={wizardError.message}
                      unknownOutcome={wizardError.unknownOutcome}
                      onRetry={() => void loadAll()}
                    />
                  ) : (
                    <>
                      <div className="flex items-center justify-between text-[14px]">
                        <span className="text-text-2">{bi(locale, 'Mount point', 'نقطة التحميل')}</span>
                        <span className="font-mono"><Bdi>{wizardInfo?.quotaInitialization?.filesystem ?? '/home'}</Bdi></span>
                      </div>
                      <StatusBadge
                        tone={wizardInfo?.quotaInitialized ? 'ok' : 'warn'}
                        label={wizardInfo?.quotaInitialized ? bi(locale, 'Quotas enforced', 'الحصص مفعلة') : reasonLabel(locale, wizardInfo?.quotaInitialization?.reason) ?? bi(locale, 'Needs initialization', 'يتطلب تهيئة')}
                      />
                    </>
                  )}
                </CardBody>
                <CardFooter>
                  <Button variant="secondary" leadingIcon={<CheckCircle2 className="size-4" />} loading={initQuotasPending} onClick={() => void handleInitQuotas()}>
                    {bi(locale, 'Initialize quotas', 'تهيئة الحصص')}
                  </Button>
                </CardFooter>
              </Card>
            </div>
          </div>
          <div className="grid grid-cols-1 lg:grid-cols-2 gap-6 items-start">
            <TimeZoneCard />
            <SwapCard />
          </div>
          <Tabs
            defaultValue="hosts-file"
            items={[
              { value: 'hosts-file', label: bi(locale, 'Hosts file', 'ملف المضيفين'), content: <HostsFileList /> },
              { value: 'ram-disks', label: bi(locale, 'RAM disks', 'أقراص الذاكرة'), content: <RamDiskList /> },
            ]}
          />
        </div>
      )}
    </div>
  )
}
