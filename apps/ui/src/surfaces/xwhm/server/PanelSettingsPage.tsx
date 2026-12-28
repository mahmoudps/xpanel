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
  extractErrorInfo,
  formatTimestamp,
  parseCommaOrLineList,
  usePageIdentity,
  type WorkspacePageProps,
} from './shared.tsx'
import { translate } from '../../../lib/i18n.tsx'
import './messages.ts'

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

// The words for each tweak the server defines; a tweak missing here reads as the server wrote it.
const TWEAK_MESSAGES: Record<string, string> = {
  'security.apiShell': 'xwhmServer.panelSettings.tweaks.apiShell',
  'sql.autotuneLimits': 'xwhmServer.panelSettings.tweaks.autotuneLimits',
  'sql.defaultCollation': 'xwhmServer.panelSettings.tweaks.defaultCollation',
  'sql.defaultMode': 'xwhmServer.panelSettings.tweaks.defaultMode',
  'sql.innodbBufferPoolByRam': 'xwhmServer.panelSettings.tweaks.innodbBufferPoolByRam',
  'sql.longQueryTime': 'xwhmServer.panelSettings.tweaks.longQueryTime',
  'sql.slowQueryLog': 'xwhmServer.panelSettings.tweaks.slowQueryLog',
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

  const [tab, setTab] = useState('general')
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
        title: translate(locale, 'xwhmServer.panelSettings.panelSettingsSaved'),
      })
    } catch (err) {
      const parsed = extractErrorInfo(err, locale)
      pushToast({
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
        title: translate(locale, 'xwhmServer.panelSettings.failedSavePanelSettings'),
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
        title: translate(locale, 'xwhmServer.panelSettings.enableLeastOneTlsProtocol'),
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
        title: translate(locale, 'xwhmServer.panelSettings.panelTlsPolicySaved'),
      })
    } catch (err) {
      const parsed = extractErrorInfo(err, locale)
      pushToast({
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
        title: translate(locale, 'xwhmServer.panelSettings.failedSaveTlsPolicy'),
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
        title: translate(locale, 'xwhmServer.panelSettings.systemTweakSettingsSaved'),
      })
    } catch (err) {
      const parsed = extractErrorInfo(err, locale)
      pushToast({
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
        title: translate(locale, 'xwhmServer.panelSettings.failedSaveTweakSettings'),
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
    const messages = TWEAK_MESSAGES[key]
    return {
      label: messages ? translate(locale, `${messages}.label`) : def?.label ?? key,
      description: messages ? translate(locale, `${messages}.description`) : def?.description,
    }
  }

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state={capabilityState} />}
        primaryAction={tab === 'general' ? {
          label: translate(locale, 'xwhmServer.panelSettings.savePanelSettings'),
          icon: <Save className="size-4" />,
          onClick: () => void handleSavePanel(),
          disabled: loading || savingPanel || !panelData,
        } : undefined}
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
          value={tab}
          onValueChange={setTab}
          items={[
            {
              value: 'general',
              label: translate(locale, 'xwhmServer.panelSettings.generalRuntime'),
              content: (
                <Card>
                  <CardHeader
                    title={translate(locale, 'xwhmServer.panelSettings.controlPanelBehavior')}
                    subtitle={translate(locale, 'xwhmServer.common.lastUpdatedUpdatedat', { updatedAt: formatTimestamp(panelData?.updatedAt, locale) })}
                    actions={
                      <StatusBadge
                        tone={offlineMode ? 'warn' : 'ok'}
                        label={offlineMode ? translate(locale, 'xwhmServer.panelSettings.maintenanceMode') : translate(locale, 'xwhmServer.panelSettings.online')}
                      />
                    }
                  />
                  <CardBody className="ds-form">
                    <LiveFormNotice form={panelForm} />
                    <div className="grid grid-cols-1 items-start gap-4 @min-[50rem]/page:grid-cols-2">
                      <Switch
                        checked={offlineMode}
                        onCheckedChange={setOfflineMode}
                        label={translate(locale, 'xwhmServer.panelSettings.offlineMaintenanceMode')}
                        description={translate(locale, 'xwhmServer.panelSettings.displayMaintenanceNoticeUserWebmail')}
                      />
                      <Field label={translate(locale, 'xwhmServer.panelSettings.maintenanceNoticeMessage')}>
                        {({ id }) => (
                          <Input
                            id={id}
                            value={offlineMessage}
                            onChange={(e) => setOfflineMessage(e.target.value)}
                          />
                        )}
                      </Field>
                    </div>

                    <Switch
                      checked={developerMode}
                      onCheckedChange={setDeveloperMode}
                      label={translate(locale, 'xwhmServer.panelSettings.developerMode')}
                      description={translate(locale, 'xwhmServer.panelSettings.panelAnswersCarryServertimingHeader')}
                    />

                    <Field
                      label={translate(locale, 'xwhmServer.panelSettings.remoteHostsSitesMayProxy')}
                      hint={translate(locale, 'xwhmServer.panelSettings.ipAddressesHostNamesAccount')}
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
                      {translate(locale, 'xwhmServer.panelSettings.savePanelSettings')}
                    </Button>
                  </CardFooter>
                </Card>
              ),
            },
            {
              value: 'tls',
              label: translate(locale, 'xwhmServer.panelSettings.panelTlsPolicy'),
              content: (
                <Card>
                  <CardHeader
                    title={translate(locale, 'xwhmServer.panelSettings.controlPlaneTlsProtocolsCiphers')}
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
                        <div className="grid grid-cols-2 gap-x-8 gap-y-4 @min-[60rem]/page:grid-cols-3">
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
                        </div>
                        <Field
                          label={translate(locale, 'xwhmServer.panelSettings.opensslCipherList')}
                          hint={translate(locale, 'xwhmServer.panelSettings.exampleHighAnullMd5')}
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
                      {translate(locale, 'xwhmServer.panelSettings.saveTlsPolicy')}
                    </Button>
                  </CardFooter>
                </Card>
              ),
            },
            {
              value: 'tweaks',
              label: translate(locale, 'xwhmServer.panelSettings.systemTweakSettings'),
              content: (
                <Card>
                  <CardHeader
                    title={translate(locale, 'xwhmServer.panelSettings.serverPanelTweakParameters')}
                    subtitle={translate(locale, 'xwhmServer.panelSettings.tunePanelSessionLimitsMailbox')}
                  />
                  <CardBody className="space-y-4">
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
                        {translate(locale, 'xwhmServer.panelSettings.noAdjustableTweakEntriesReturned')}
                      </p>
                    ) : (
                      <div className="grid grid-cols-1 items-start gap-x-8 gap-y-4 sm:grid-cols-2 @min-[60rem]/page:grid-cols-3">
                        {tweakEntries.map(([key, val]) => {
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
                        })}
                      </div>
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
                      {translate(locale, 'xwhmServer.panelSettings.saveTweakSettings')}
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
