import { CheckCircle2, RefreshCw, Save } from 'lucide-react'
import { useMemo, useState } from 'react'
import {
  Bdi,
  Button,
  Card,
  CardBody,
  CardFooter,
  CardHeader,
  Column,
  Columns,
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
  type ToastInput,
} from '../../../components/index.ts'
import { apiGet, apiPost, apiPut } from '../../../lib/api-client.ts'
import { isolate } from '../../../lib/formatters.ts'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import { partialResult } from '../../../lib/partial-result.ts'
import { reasonLabel, stateLabel } from '../../../lib/state-labels.ts'
import type { LocaleCode } from '../../../lib/types.ts'
import { webStackName } from '../../../lib/web-stack.ts'
import {
  extractErrorInfo,
  formatReconcileSummary,
  parseCommaOrLineList,
  usePageIdentity,
  type WorkspacePageProps,
} from './shared.tsx'
import { HostsFileList, RamDiskList, SwapCard, TimeZoneCard } from './LinuxTools.tsx'
import { translate } from '../../../lib/i18n.tsx'
import './messages.ts'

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

interface QuotaInitReply {
  readonly filesystem: string
  readonly quota: { readonly status: string }
  /** The accounts whose disk limit the server did not take. */
  readonly diskLimitGaps: readonly { readonly username: string }[]
}

/** Whether the quotas are on now and hold every plan's disk limit. */
export function quotaInitResult({ filesystem, quota, diskLimitGaps }: QuotaInitReply, locale: LocaleCode): ToastInput {
  if (quota.status !== 'enabled') {
    return {
      tone: 'warn',
      title: translate(locale, 'xwhmServer.setupServer.quotasStillOff'),
      description: translate(locale, 'xwhmServer.setupServer.quotasStillOffNext', {
        command: isolate(`xpanel-ctl quota-setup --apply --yes ${filesystem}`, locale),
      }),
    }
  }
  return partialResult(locale, {
    title: translate(locale, diskLimitGaps.length > 0 ? 'xwhmServer.setupServer.quotasOnLimitsRefused' : 'xwhmServer.setupServer.quotasOn'),
    failed: diskLimitGaps.map(({ username }) => username),
  })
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
        title: translate(locale, 'xwhmServer.setupServer.serverSettingsSaved'),
        description: formatReconcileSummary(res.reconcile, locale) ?? undefined,
        tone: 'ok',
      })
      await loadAll()
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      pushToast({ title: t('states.actionFailed', { action: t('xwhmServer.setupServer.saveServerSettings') }), description: info.message, tone: info.unknownOutcome ? 'warn' : 'bad' })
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
        title: translate(locale, 'xwhmServer.setupServer.hostnameUpdated'),
        description: res.application.nativeApplied
          ? translate(locale, 'xwhmServer.setupServer.kernelHostnameKernelhostname', { kernelHostname: res.application.kernelHostname ?? '' })
          : translate(locale, 'xwhmServer.setupServer.savedConfigurationHostKernelSync'),
        tone: res.application.nativeApplied ? 'ok' : 'warn',
      })
      await loadAll()
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      pushToast({ title: t('states.actionFailed', { action: t('xwhmServer.setupServer.setHostname') }), description: info.message, tone: 'bad' })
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
        title: translate(locale, 'xwhmServer.setupServer.dnsResolversSaved'),
        description: res.refused ?? (res.applied ? translate(locale, 'xwhmServer.setupServer.appliedHost') : undefined),
        tone: res.refused ? 'warn' : 'ok',
      })
      await loadAll()
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      pushToast({ title: t('states.actionFailed', { action: t('xwhmServer.setupServer.saveResolvers') }), description: info.message, tone: 'bad' })
    } finally {
      setSavingResolvers(false)
    }
  }

  const quotaFilesystem = wizardInfo?.quotaInitialization?.filesystem
  const handleInitQuotas = async () => {
    if (!quotaFilesystem) return
    setInitQuotasPending(true)
    try {
      const reply = await apiPost<QuotaInitReply>('/api/server/quotas/init', { filesystem: quotaFilesystem })
      pushToast(quotaInitResult(reply, locale))
      await loadAll()
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      pushToast({ title: t('states.actionFailed', { action: t('xwhmServer.setupServer.initializeQuotas') }), description: info.message, tone: 'warn' })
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
          label: translate(locale, 'xwhmServer.setupServer.saveServerSettings'),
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
                label: translate(locale, 'xwhmServer.setupServer.setupStatus'),
                value: !wizardInfo ? t('states.unavailable') : wizardInfo.setupComplete ? translate(locale, 'xwhmServer.setupServer.completed') : translate(locale, 'xwhmServer.setupServer.pending'),
                badge: wizardInfo
                  ? { tone: wizardInfo.setupComplete ? 'ok' : 'warn', label: wizardInfo.setupComplete ? translate(locale, 'xwhmServer.common.ready') : translate(locale, 'xwhmServer.setupServer.setup') }
                  : undefined,
              },
              {
                id: 'hostname',
                label: translate(locale, 'xwhmServer.common.hostname'),
                value: <Bdi>{settings?.hostname ?? '—'}</Bdi>,
              },
              {
                id: 'engine',
                label: translate(locale, 'xwhmServer.setupServer.webEngine'),
                value: settings ? <Bdi>{webStackName(settings.engine)}</Bdi> : '—',
              },
              {
                id: 'quotas',
                label: translate(locale, 'xwhmServer.setupServer.filesystemQuotas'),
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

          <Columns split="7:5">
            <Card>
              <CardHeader
                title={translate(locale, 'xwhmServer.setupServer.hostnameNameserversContact')}
              />
              <CardBody className="ds-form">
                <LiveFormNotice form={settingsForm} />
                <Field label={translate(locale, 'xwhmServer.setupServer.serverHostnameFqdn')} required>
                  {({ id }) => (
                    <div className="flex flex-wrap gap-2">
                      <Input id={id} className="flex-1 min-w-[200px]" technicalLtr value={hostname} onChange={(e) => setHostname(e.target.value)} />
                      <Button variant="secondary" loading={savingHostname} onClick={() => void handleApplyHostname()}>
                        {translate(locale, 'xwhmServer.setupServer.setHostname')}
                      </Button>
                    </div>
                  )}
                </Field>

                <Field label={translate(locale, 'xwhmServer.setupServer.administratorEmail')} required>
                  {({ id }) => <Input id={id} type="email" technicalLtr value={adminEmail} onChange={(e) => setAdminEmail(e.target.value)} />}
                </Field>

                <Field
                  label={translate(locale, 'xwhmServer.setupServer.defaultNameserversOnePerLine')}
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

                <Field label={translate(locale, 'xwhmServer.setupServer.webEngine')}>
                  {({ id }) => (
                    <Select
                      id={id}
                      value={engine}
                      onValueChange={(v) => setEngine(v as 'apache' | 'openlitespeed')}
                      options={[
                        { value: 'apache', label: webStackName('apache') },
                        { value: 'openlitespeed', label: webStackName('openlitespeed') },
                      ]}
                    />
                  )}
                </Field>
              </CardBody>
              <CardFooter>
                <Button variant="primary" loading={savingSettings} onClick={() => void handleSaveSettings()}>
                  {translate(locale, 'xwhmServer.setupServer.saveServerSettings')}
                </Button>
              </CardFooter>
            </Card>

            <Column>
              <Card>
                <CardHeader title={translate(locale, 'xwhmServer.setupServer.dnsResolversEtcResolvConf')} />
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
                    label={translate(locale, 'xwhmServer.setupServer.resolverIpAddressesOnePer')}
                    hint={data && data.resolvers.resolvers === null && data.hostResolvers
                      ? translate(locale, 'xwhmServer.setupServer.useServerNowXpanelManages')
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
                    {translate(locale, 'xwhmServer.setupServer.saveResolvers')}
                  </Button>
                </CardFooter>
              </Card>

              <Card>
                <CardHeader title={translate(locale, 'xwhmServer.setupServer.filesystemQuotasTitle')} />
                <CardBody>
                  {wizardError ? (
                    <ErrorState
                      tone="warn"
                      title={t('states.partialDataTitle')}
                      message={wizardError.message}
                      unknownOutcome={wizardError.unknownOutcome}
                      onRetry={() => void loadAll()}
                    />
                  ) : (
                    <div className="flex flex-wrap items-center gap-2 text-[14px]">
                      <span className="text-text-2">{translate(locale, 'xwhmServer.setupServer.mountPoint')}</span>
                      <Bdi className="me-2 font-mono">{quotaFilesystem ?? '—'}</Bdi>
                      <StatusBadge
                        tone={wizardInfo?.quotaInitialized ? 'ok' : 'warn'}
                        label={wizardInfo?.quotaInitialized ? translate(locale, 'xwhmServer.setupServer.quotasEnforced') : reasonLabel(locale, wizardInfo?.quotaInitialization?.reason) ?? translate(locale, 'xwhmServer.setupServer.needsInitialization')}
                      />
                    </div>
                  )}
                </CardBody>
                <CardFooter>
                  <Button variant="secondary" leadingIcon={<CheckCircle2 className="size-4" />} loading={initQuotasPending} disabled={!quotaFilesystem} onClick={() => void handleInitQuotas()}>
                    {translate(locale, 'xwhmServer.setupServer.initializeQuotas')}
                  </Button>
                </CardFooter>
              </Card>
            </Column>
          </Columns>
          <Columns>
            <TimeZoneCard />
            <SwapCard />
          </Columns>
          <Tabs
            defaultValue="hosts-file"
            items={[
              { value: 'hosts-file', label: translate(locale, 'xwhmServer.setupServer.hostsFile'), content: <HostsFileList /> },
              { value: 'ram-disks', label: translate(locale, 'xwhmServer.setupServer.ramDisks'), content: <RamDiskList /> },
            ]}
          />
        </div>
      )}
    </div>
  )
}
