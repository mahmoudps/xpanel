import { Activity, AlertTriangle, Plus, RefreshCw, Save, Send, Trash2, Webhook } from 'lucide-react'
import { useMemo, useState } from 'react'
import {
  Bdi,
  Button,
  Card,
  CardBody,
  CardFooter,
  CardHeader,
  ConfirmDialog,
  DataTable,
  DateCell,
  Drawer,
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
  useForm,
  useToast,
  type DataTableColumn,
  type RowAction,
} from '../../../components/index.ts'
import { apiGet, apiPost, apiPut } from '../../../lib/api-client.ts'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import {
  extractErrorInfo,
  formatCount,
  formatTimestamp,
  parseCommaOrLineList,
  usePageIdentity,
  type WorkspacePageProps,
} from './shared.tsx'
import { isolate } from '../../../lib/formatters.ts'
import { translate } from '../../../lib/i18n.tsx'
import { stateLabel } from '../../../lib/state-labels.ts'
import { MonitorConnection } from './MonitorConnection.tsx'
import './messages.ts'

interface IntegrationEndpoint {
  readonly id?: string
  readonly url: string
  readonly events: readonly string[]
  readonly active: boolean
  readonly secretPresent?: boolean
}

interface IntegrationsResponse {
  readonly endpoints: readonly IntegrationEndpoint[]
  readonly events: readonly string[]
  readonly signatureScheme: string
  readonly savedRevision: string
  readonly activeRevision: string
  readonly egress: { readonly state: string; readonly reason: string | null }
  readonly deliveries?: readonly {
    readonly id?: string
    readonly endpointId?: string
    readonly event?: string
    readonly state: string
    readonly status?: number | null
    readonly at?: string
  }[]
}

interface MetricsExportResponse {
  readonly config: { readonly enabled: boolean; readonly allow: readonly string[] }
  readonly revision: string
  readonly path: string
  readonly scope: string
}

interface ErrorReportingResponse {
  readonly config: { readonly dsn: string | null; readonly environment: string; readonly sampleRate: number }
  readonly revision: string
}

export default function IntegrationsPage(props: WorkspacePageProps) {
  const { locale, t, pageTitle, breadcrumbs, capabilityState } = usePageIdentity(props)
  const { pushToast } = useToast()

  const { data, loading, error: loadError, reload: loadAll } = useLiveResource(async (signal) => {
    const [intRes, metRes, errRes] = await Promise.allSettled([
      apiGet<IntegrationsResponse>('/api/server/integrations', { signal }),
      apiGet<MetricsExportResponse>('/api/server/metrics-export', { signal }),
      apiGet<ErrorReportingResponse>('/api/server/error-reporting', { signal }),
    ])
    if (intRes.status === 'rejected') throw intRes.reason
    return {
      intData: intRes.value,
      metricsData: metRes.status === 'fulfilled' ? metRes.value : null,
      metricsFailure: metRes.status === 'rejected' ? (metRes.reason as unknown) : null,
      errRepData: errRes.status === 'fulfilled' ? errRes.value : null,
      errRepFailure: errRes.status === 'rejected' ? (errRes.reason as unknown) : null,
    }
  })
  const intData = data?.intData ?? null
  const metricsData = data?.metricsData ?? null
  const errRepData = data?.errRepData ?? null
  const error = loadError ? extractErrorInfo(loadError, locale) : null
  const metricsError = data?.metricsFailure ? extractErrorInfo(data.metricsFailure, locale) : null
  const errRepError = data?.errRepFailure ? extractErrorInfo(data.errRepFailure, locale) : null

  const [drawerOpen, setDrawerOpen] = useState(false)
  const [editingIndex, setEditingIndex] = useState<number | null>(null)
  const [epUrl, setEpUrl] = useState('')
  const [epSecret, setEpSecret] = useState('')
  const [epActive, setEpActive] = useState(true)
  const [epEvents, setEpEvents] = useState<string[]>([])
  const [savingEndpoint, setSavingEndpoint] = useState(false)
  const [deleteTargetIndex, setDeleteTargetIndex] = useState<number | null>(null)
  // The revision the drawer or delete dialog was opened at: rows are addressed by index, so a
  // concurrent change must make the save fail (409) rather than edit or remove a shifted row.
  const [openedRevision, setOpenedRevision] = useState('')
  const [testingId, setTestingId] = useState<string | null>(null)

  const savedMetrics = useMemo(
    () =>
      metricsData
        ? {
            metricsEnabled: metricsData.config.enabled,
            metricsAllowText: metricsData.config.allow.join('\n'),
            revision: metricsData.revision,
          }
        : null,
    [metricsData],
  )
  const metricsForm = useLiveForm(savedMetrics, { metricsEnabled: false, metricsAllowText: '', revision: '' })
  const { metricsEnabled, metricsAllowText } = metricsForm.values
  const setMetricsEnabled = (value: boolean) => metricsForm.set('metricsEnabled', value)
  const setMetricsAllowText = (value: string) => metricsForm.set('metricsAllowText', value)
  const [savingMetrics, setSavingMetrics] = useState(false)

  const savedErrRep = useMemo(
    () =>
      errRepData
        ? {
            sentryDsn: errRepData.config.dsn ?? '',
            sentryEnv: errRepData.config.environment,
            sentrySampleRate: String(errRepData.config.sampleRate),
            revision: errRepData.revision,
          }
        : null,
    [errRepData],
  )
  const errRepForm = useLiveForm(savedErrRep, {
    sentryDsn: '',
    sentryEnv: 'production',
    sentrySampleRate: '0.1',
    revision: '',
  })
  const { sentryDsn, sentryEnv, sentrySampleRate } = errRepForm.values
  const setSentryDsn = (value: string) => errRepForm.set('sentryDsn', value)
  const setSentryEnv = (value: string) => errRepForm.set('sentryEnv', value)
  const setSentrySampleRate = (value: string) => errRepForm.set('sentrySampleRate', value)
  const [savingErrRep, setSavingErrRep] = useState(false)
  const [testingErrRep, setTestingErrRep] = useState(false)

  const openAddDrawer = () => {
    setEditingIndex(null)
    setEpUrl('')
    setEpSecret('')
    setEpActive(true)
    setEpEvents([...(intData?.events ?? []).slice(0, 3)])
    setOpenedRevision(intData?.savedRevision ?? '')
    setDrawerOpen(true)
  }

  const openEditDrawer = (idx: number, row: IntegrationEndpoint) => {
    setEditingIndex(idx)
    setEpUrl(row.url)
    setEpSecret('')
    setEpActive(row.active)
    setEpEvents([...row.events])
    setOpenedRevision(intData?.savedRevision ?? '')
    setDrawerOpen(true)
  }

  const handleSaveEndpoint = async () => {
    if (!intData) return
    setSavingEndpoint(true)
    try {
      const current = [...intData.endpoints]
      const nextItem: Record<string, unknown> = {
        url: epUrl.trim(),
        events: epEvents,
        active: epActive,
      }
      if (editingIndex !== null && current[editingIndex]?.id) {
        nextItem.id = current[editingIndex]?.id
      }
      if (epSecret.trim()) {
        nextItem.secret = epSecret.trim()
      }
      const nextEndpoints =
        editingIndex !== null
          ? current.map((item, idx) => (idx === editingIndex ? nextItem : item))
          : [...current, nextItem]

      await apiPut<IntegrationsResponse>('/api/server/integrations', {
        config: { endpoints: nextEndpoints },
        expectedSavedRevision: openedRevision,
      })
      setDrawerOpen(false)
      await loadAll()
      pushToast({
        tone: 'ok',
        title: translate(locale, 'xwhmServer.integrations.webhookEndpointSaved'),
      })
    } catch (err) {
      const parsed = extractErrorInfo(err, locale)
      pushToast({
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
        title: translate(locale, 'xwhmServer.integrations.failedSaveWebhookEndpoint'),
        description: parsed.message,
      })
    } finally {
      setSavingEndpoint(false)
    }
  }

  const handleDeleteEndpoint = async () => {
    if (!intData || deleteTargetIndex === null) return
    const nextEndpoints = intData.endpoints.filter((_, idx) => idx !== deleteTargetIndex)
    await apiPut<IntegrationsResponse>('/api/server/integrations', {
      config: { endpoints: nextEndpoints },
      expectedSavedRevision: openedRevision,
    })
    await loadAll()
    pushToast({
      tone: 'ok',
      title: translate(locale, 'xwhmServer.integrations.webhookEndpointRemoved'),
    })
  }

  const handleTestEndpoint = async (id: string | undefined) => {
    if (!id) return
    setTestingId(id)
    try {
      await apiPost('/api/server/integrations/test', { id })
      pushToast({
        tone: 'ok',
        title: translate(locale, 'xwhmServer.integrations.testWebhookSent'),
      })
      await loadAll()
    } catch (err) {
      const parsed = extractErrorInfo(err, locale)
      pushToast({
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
        title: translate(locale, 'xwhmServer.integrations.webhookTestFailed'),
        description: parsed.message,
      })
    } finally {
      setTestingId(null)
    }
  }

  const handleSaveMetrics = async () => {
    if (!metricsData) return
    setSavingMetrics(true)
    try {
      await apiPut<MetricsExportResponse>('/api/server/metrics-export', {
        config: {
          enabled: metricsEnabled,
          allow: parseCommaOrLineList(metricsAllowText),
        },
        expectedRevision: metricsForm.values.revision,
      })
      metricsForm.markSaved()
      await loadAll()
      pushToast({
        tone: 'ok',
        title: translate(locale, 'xwhmServer.integrations.metricsExportSettingsSaved'),
      })
    } catch (err) {
      const parsed = extractErrorInfo(err, locale)
      pushToast({
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
        title: translate(locale, 'xwhmServer.integrations.failedSaveMetricsExport'),
        description: parsed.message,
      })
    } finally {
      setSavingMetrics(false)
    }
  }

  const reportingForm = useForm()
  const handleSaveErrorReporting = async () => {
    if (!errRepData || !reportingForm.check()) return
    const rate = Number(sentrySampleRate)
    setSavingErrRep(true)
    try {
      await apiPut<ErrorReportingResponse>('/api/server/error-reporting', {
        config: {
          dsn: sentryDsn.trim() || null,
          environment: sentryEnv.trim() || 'production',
          sampleRate: rate,
        },
        expectedRevision: errRepForm.values.revision,
      })
      errRepForm.markSaved()
      await loadAll()
      pushToast({
        tone: 'ok',
        title: translate(locale, 'xwhmServer.integrations.errorReportingConfigurationSaved'),
      })
    } catch (err) {
      const parsed = extractErrorInfo(err, locale)
      pushToast({
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
        title: translate(locale, 'xwhmServer.integrations.failedSaveErrorReporting'),
        description: parsed.message,
      })
    } finally {
      setSavingErrRep(false)
    }
  }

  const handleTestErrorReporting = async () => {
    setTestingErrRep(true)
    try {
      await apiPost('/api/server/error-reporting/test')
      pushToast({
        tone: 'ok',
        title: translate(locale, 'xwhmServer.integrations.syntheticErrorEventDispatched'),
      })
    } catch (err) {
      const parsed = extractErrorInfo(err, locale)
      pushToast({
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
        title: translate(locale, 'xwhmServer.integrations.errorReportingTestFailed'),
        description: parsed.message,
      })
    } finally {
      setTestingErrRep(false)
    }
  }

  const endpointColumns = useMemo<DataTableColumn<IntegrationEndpoint>[]>(
    () => [
      {
        id: 'url',
        header: translate(locale, 'xwhmServer.integrations.endpointUrl'),
        mobileRole: 'primary',
        sortValue: (row) => row.url,
        cell: (row) => <span className="font-mono text-[13px] wrap-anywhere"><Bdi>{row.url}</Bdi></span>,
      },
      {
        id: 'events',
        header: translate(locale, 'xwhmServer.integrations.events'),
        mobileRole: 'secondary',
        cell: (row) => (
          <span>{translate(locale, 'xwhmServer.integrations.eventscountSubscribed', { eventsCount: formatCount(row.events.length, locale) })}</span>
        ),
      },
      {
        id: 'active',
        header: translate(locale, 'common.status'),
        mobileRole: 'metric',
        cell: (row) => (
          <StatusBadge
            tone={row.active ? 'ok' : 'neutral'}
            label={row.active ? translate(locale, 'common.active') : translate(locale, 'xwhmServer.common.paused')}
          />
        ),
      },
      {
        id: 'delivery',
        header: translate(locale, 'xwhmServer.integrations.lastDelivery'),
        mobileRole: 'secondary',
        cell: (row) => {
          // The newest comes first.
          const last = intData?.deliveries?.find(d => d.endpointId === row.id)
          if (!last) return <span className="text-muted">{translate(locale, 'xwhmServer.integrations.nothingSentYet')}</span>
          return (
            <span className="inline-flex flex-wrap items-center gap-x-2 gap-y-1">
              <StatusBadge
                tone={last.state === 'delivered' ? 'ok' : last.state === 'pending' ? 'warn' : 'bad'}
                label={stateLabel(locale, last.state)}
              />
              {last.status != null && last.state !== 'delivered' && <Bdi className="font-mono text-[13px]">HTTP {last.status}</Bdi>}
              {last.at && <DateCell>{formatTimestamp(last.at, locale)}</DateCell>}
            </span>
          )
        },
      },
    ],
    [locale, intData?.deliveries],
  )

  const endpointActions: readonly RowAction<IntegrationEndpoint>[] = [
    {
      id: 'edit',
      action: row => (
        <Button size="sm" variant="ghost" onClick={() => openEditDrawer(intData?.endpoints.indexOf(row) ?? -1, row)}>
          {t('common.edit')}
        </Button>
      ),
    },
    {
      id: 'test',
      action: row => row.id && (
        <Button
          size="sm"
          variant="ghost"
          loading={testingId === row.id}
          aria-label={translate(locale, 'xwhmServer.integrations.sendTestEvent')}
          onClick={() => void handleTestEndpoint(row.id)}
        >
          <Send className="size-4" />
        </Button>
      ),
    },
    {
      id: 'delete',
      action: row => (
        <Button
          size="sm"
          variant="ghost"
          aria-label={t('common.delete')}
          onClick={() => {
            setOpenedRevision(intData?.savedRevision ?? '')
            setDeleteTargetIndex(intData?.endpoints.indexOf(row) ?? -1)
          }}
        >
          <Trash2 className="size-4" />
        </Button>
      ),
    },
  ]

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state={capabilityState} />}
        primaryAction={{
          label: translate(locale, 'xwhmServer.integrations.addWebhookEndpoint'),
          icon: <Plus className="size-4" />,
          onClick: openAddDrawer,
          disabled: loading || !intData,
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
          defaultValue="webhooks"
          items={[
            {
              value: 'webhooks',
              label: translate(locale, 'xwhmServer.integrations.outboundWebhooks'),
              content: (
                <DataTable
                  rows={[...(intData?.endpoints ?? [])]}
                  columns={endpointColumns}
                  rowActions={endpointActions}
                  getRowId={(r) => r.id ?? r.url}
                  getRowLabel={(r) => r.url}
                  searchable
                  emptyTitle={translate(locale, 'xwhmServer.integrations.noOutboundWebhooksConfigured')}
                  emptyDescription={translate(locale, 'xwhmServer.integrations.deliverSignedLifecycleSystemEvents')}
                  emptyAction={
                    <Button variant="primary" onClick={openAddDrawer}>
                      {translate(locale, 'xwhmServer.integrations.addWebhookEndpoint')}
                    </Button>
                  }
                />
              ),
            },
            {
              value: 'metrics',
              label: translate(locale, 'xwhmServer.integrations.metricsExport'),
              content: (
                <div className="space-y-6">
                <Card>
                  <CardHeader
                    title={translate(locale, 'xwhmServer.integrations.serverMetrics')}
                    subtitle={translate(locale, 'xwhmServer.integrations.servedPathScopeScope', { path: isolate(metricsData?.path ?? '/api/metrics', locale), scope: isolate(metricsData?.scope ?? 'metrics:read', locale) })}
                    actions={<Activity className="size-4 text-text-2" />}
                  />
                  <CardBody className="ds-form">
                    <LiveFormNotice form={metricsForm} />
                    {metricsError ? (
                      <ErrorState
                        tone="warn"
                        title={t('states.partialDataTitle')}
                        message={metricsError.message}
                        unknownOutcome={metricsError.unknownOutcome}
                        onRetry={() => void loadAll()}
                      />
                    ) : (
                      <>
                        <Switch
                          checked={metricsEnabled}
                          onCheckedChange={setMetricsEnabled}
                          label={translate(locale, 'xwhmServer.integrations.enableMetricsExport')}
                        />
                        <Field label={translate(locale, 'xwhmServer.integrations.allowedReaderIpAddresses')}>
                          {({ id }) => (
                            <textarea
                              id={id}
                              rows={4}
                              dir="ltr"
                              value={metricsAllowText}
                              onChange={(e) => setMetricsAllowText(e.target.value)}
                              placeholder={'192.0.2.10\n2001:db8::10'}
                              className="ds-input font-mono"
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
                      loading={savingMetrics}
                      disabled={!metricsData}
                      onClick={() => void handleSaveMetrics()}
                    >
                      {translate(locale, 'xwhmServer.integrations.saveMetricsExport')}
                    </Button>
                  </CardFooter>
                </Card>
                {metricsData && <MonitorConnection path={metricsData.path} scope={metricsData.scope} />}
                </div>
              ),
            },
            {
              value: 'error-reporting',
              label: translate(locale, 'xwhmServer.integrations.errorTelemetrySentry'),
              content: (
                <Card form={reportingForm}>
                  <CardHeader
                    title={translate(locale, 'xwhmServer.integrations.externalErrorReporting')}
                    subtitle={translate(locale, 'xwhmServer.integrations.whatIsReported')}
                    actions={<AlertTriangle className="size-4 text-text-2" />}
                  />
                  <CardBody className="ds-form">
                    <LiveFormNotice form={errRepForm} />
                    {errRepError ? (
                      <ErrorState
                        tone="warn"
                        title={t('states.partialDataTitle')}
                        message={errRepError.message}
                        unknownOutcome={errRepError.unknownOutcome}
                        onRetry={() => void loadAll()}
                      />
                    ) : (
                      <>
                        <Field
                          label={translate(locale, 'xwhmServer.integrations.sentryDsnLeaveEmptyDisable')}
                        >
                          {({ id }) => (
                            <Input
                              id={id}
                              technicalLtr
                              value={sentryDsn}
                              onChange={(e) => setSentryDsn(e.target.value)}
                              placeholder="https://key@sentry.example.com/1"
                            />
                          )}
                        </Field>
                        <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
                          <Field label={translate(locale, 'xwhmServer.integrations.environmentTag')}>
                            {({ id }) => (
                              <Input
                                id={id}
                                technicalLtr
                                value={sentryEnv}
                                onChange={(e) => setSentryEnv(e.target.value)}
                              />
                            )}
                          </Field>
                          <Field label={translate(locale, 'xwhmServer.integrations.sampleRate001')} required>
                            {({ id }) => (
                              <Input
                                id={id}
                                technicalLtr
                                type="number"
                                step="0.05"
                                min={0}
                                max={1}
                                value={sentrySampleRate}
                                onChange={(e) => setSentrySampleRate(e.target.value)}
                              />
                            )}
                          </Field>
                        </div>
                      </>
                    )}
                  </CardBody>
                  <CardFooter className="flex flex-wrap items-center gap-3">
                    <Button
                      variant="primary"
                      leadingIcon={<Save className="size-4" />}
                      loading={savingErrRep}
                      disabled={!errRepData}
                      onClick={() => void handleSaveErrorReporting()}
                    >
                      {translate(locale, 'xwhmServer.integrations.saveErrorReporting')}
                    </Button>
                    <Button
                      variant="secondary"
                      leadingIcon={<Send className="size-4" />}
                      loading={testingErrRep}
                      disabled={!errRepData || !sentryDsn.trim()}
                      onClick={() => void handleTestErrorReporting()}
                    >
                      {translate(locale, 'xwhmServer.integrations.sendTestEvent')}
                    </Button>
                  </CardFooter>
                </Card>
              ),
            },
          ]}
        />
      )}

      <Drawer
        open={drawerOpen}
        onOpenChange={setDrawerOpen}
        title={editingIndex !== null
          ? translate(locale, 'xwhmServer.integrations.editWebhookEndpoint')
          : translate(locale, 'xwhmServer.integrations.newWebhookEndpoint')}
        footer={
          <div className="flex items-center justify-end gap-2">
            <Button variant="ghost" onClick={() => setDrawerOpen(false)}>{t('common.cancel')}</Button>
            <Button
              variant="primary"
              leadingIcon={<Webhook className="size-4" />}
              loading={savingEndpoint}
              onClick={() => void handleSaveEndpoint()}
            >
              {t('common.save')}
            </Button>
          </div>
        }
      >
        <div className="ds-form">
          <Field
            label={translate(locale, 'xwhmServer.integrations.httpsDestinationUrl')}
            required
            problem={/^https:\/\/[^\s/]/i.test(epUrl.trim()) ? null : t('forms.url')}
          >
            {({ id }) => (
              <Input
                id={id}
                type="url"
                technicalLtr
                value={epUrl}
                onChange={(e) => setEpUrl(e.target.value)}
                placeholder="https://hooks.example.com/xpanel"
              />
            )}
          </Field>

          <Field
            label={translate(locale, 'xwhmServer.integrations.signingSecretOptionalEdit')}
          >
            {({ id }) => (
              <Input
                id={id}
                type="password"
                technicalLtr
                autoComplete="new-password"
                value={epSecret}
                onChange={(e) => setEpSecret(e.target.value)}
                onGenerate={setEpSecret}
              />
            )}
          </Field>

          <Switch
            checked={epActive}
            onCheckedChange={setEpActive}
            label={translate(locale, 'xwhmServer.integrations.endpointEnabled')}
          />

          <div className="space-y-2 pt-2 border-t border-line">
            <div className="text-[14px] font-medium">
              {translate(locale, 'xwhmServer.integrations.eventsDelivered')}
            </div>
            {(intData?.events ?? []).map((ev) => (
              <Switch
                key={ev}
                checked={epEvents.includes(ev)}
                onCheckedChange={(checked) =>
                  setEpEvents((prev) =>
                    checked ? [...new Set([...prev, ev])] : prev.filter((item) => item !== ev),
                  )
                }
                label={ev}
              />
            ))}
          </div>
        </div>
      </Drawer>

      <ConfirmDialog
        reversible={false}
        open={deleteTargetIndex !== null}
        onOpenChange={(open) => {
          if (!open) setDeleteTargetIndex(null)
        }}
        title={translate(locale, 'xwhmServer.integrations.deleteWebhookEndpoint')}
        description={translate(locale, 'xwhmServer.integrations.eventsNoLongerSentAddress')}
        targetLabel={deleteTargetIndex === null ? '' : intData?.endpoints[deleteTargetIndex]?.url ?? ''}
        confirmLabel={t('common.delete')}
        destructive
        onConfirm={handleDeleteEndpoint}
      />
    </div>
  )
}
