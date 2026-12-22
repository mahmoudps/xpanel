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
  useToast,
  type DataTableColumn,
} from '../../../components/index.ts'
import { apiGet, apiPost, apiPut } from '../../../lib/api-client.ts'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import {
  bi,
  extractErrorInfo,
  formatCount,
  parseCommaOrLineList,
  usePageIdentity,
  type WorkspacePageProps,
} from './shared.tsx'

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
    readonly status?: number
    readonly at?: string
    readonly ok?: boolean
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
    if (!epUrl.trim()) {
      pushToast({
        tone: 'bad',
        title: bi(locale, 'Webhook URL is required', 'رابط Webhook مطلوب'),
      })
      return
    }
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
        title: bi(locale, 'Webhook endpoint saved', 'تم حفظ نقطة Webhook'),
      })
    } catch (err) {
      const parsed = extractErrorInfo(err, locale)
      pushToast({
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
        title: bi(locale, 'Failed to save webhook endpoint', 'تعذر حفظ نقطة Webhook'),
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
      title: bi(locale, 'Webhook endpoint removed', 'تمت إزالة نقطة Webhook'),
    })
  }

  const handleTestEndpoint = async (id: string | undefined) => {
    if (!id) return
    setTestingId(id)
    try {
      await apiPost('/api/server/integrations/test', { id })
      pushToast({
        tone: 'ok',
        title: bi(locale, 'Test webhook sent', 'تم إرسال اختبار Webhook'),
      })
      await loadAll()
    } catch (err) {
      const parsed = extractErrorInfo(err, locale)
      pushToast({
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
        title: bi(locale, 'Webhook test failed', 'فشل اختبار Webhook'),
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
        title: bi(locale, 'Metrics export settings saved', 'تم حفظ إعدادات تصدير القياسات'),
      })
    } catch (err) {
      const parsed = extractErrorInfo(err, locale)
      pushToast({
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
        title: bi(locale, 'Failed to save metrics export', 'تعذر حفظ إعدادات القياسات'),
        description: parsed.message,
      })
    } finally {
      setSavingMetrics(false)
    }
  }

  const handleSaveErrorReporting = async () => {
    if (!errRepData) return
    const rate = Number.parseFloat(sentrySampleRate)
    if (!Number.isFinite(rate) || rate < 0 || rate > 1) {
      pushToast({
        tone: 'bad',
        title: bi(locale, 'Sample rate must be between 0 and 1', 'يجب أن يكون معدل أخذ العينات بين 0 و 1'),
      })
      return
    }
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
        title: bi(locale, 'Error reporting configuration saved', 'تم حفظ إعدادات تقارير الأخطاء'),
      })
    } catch (err) {
      const parsed = extractErrorInfo(err, locale)
      pushToast({
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
        title: bi(locale, 'Failed to save error reporting', 'تعذر حفظ تقارير الأخطاء'),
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
        title: bi(locale, 'Synthetic error event dispatched', 'تم إرسال حدث خطأ تجريبي'),
      })
    } catch (err) {
      const parsed = extractErrorInfo(err, locale)
      pushToast({
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
        title: bi(locale, 'Error reporting test failed', 'فشل اختبار تقارير الأخطاء'),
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
        header: bi(locale, 'Endpoint URL', 'رابط نقطة النهاية'),
        mobileRole: 'primary',
        sortValue: (row) => row.url,
        cell: (row) => <span className="font-mono text-[13px] break-all"><Bdi>{row.url}</Bdi></span>,
      },
      {
        id: 'events',
        header: bi(locale, 'Events', 'الأحداث'),
        mobileRole: 'secondary',
        cell: (row) => (
          <span>{bi(locale, `${formatCount(row.events.length, locale)} subscribed`, `${formatCount(row.events.length, locale)} حدث`)}</span>
        ),
      },
      {
        id: 'active',
        header: bi(locale, 'Status', 'الحالة'),
        mobileRole: 'metric',
        cell: (row) => (
          <StatusBadge
            tone={row.active ? 'ok' : 'neutral'}
            label={row.active ? bi(locale, 'Active', 'نشط') : bi(locale, 'Paused', 'متوقف')}
          />
        ),
      },
      {
        id: 'actions',
        header: t('common.actions'),
        align: 'end',
        mobileRole: 'actions',
        cell: (row) => {
          const idx = intData?.endpoints.indexOf(row) ?? -1
          return (
            <div className="flex items-center justify-end gap-1">
              {row.id ? (
                <Button
                  size="sm"
                  variant="ghost"
                  loading={testingId === row.id}
                  onClick={() => void handleTestEndpoint(row.id)}
                >
                  <Send className="size-4" />
                </Button>
              ) : null}
              <Button size="sm" variant="ghost" onClick={() => openEditDrawer(idx, row)}>
                {t('common.edit')}
              </Button>
              <Button
                size="sm"
                variant="ghost"
                aria-label={t('common.delete')}
                onClick={() => {
                  setOpenedRevision(intData?.savedRevision ?? '')
                  setDeleteTargetIndex(idx)
                }}
              >
                <Trash2 className="size-4" />
              </Button>
            </div>
          )
        },
      },
    ],
    [intData?.endpoints, intData?.savedRevision, locale, t, testingId],
  )

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state={capabilityState} />}
        primaryAction={{
          label: bi(locale, 'Add webhook endpoint', 'إضافة نقطة Webhook'),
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
              label: bi(locale, 'Outbound webhooks', 'نقاط Webhook الصادرة'),
              content: (
                <DataTable
                  rows={[...(intData?.endpoints ?? [])]}
                  columns={endpointColumns}
                  getRowId={(r) => r.id ?? r.url}
                  getRowLabel={(r) => r.url}
                  searchable
                  emptyTitle={bi(locale, 'No outbound webhooks configured', 'لا توجد نقاط Webhook صادرة مكونة')}
                  emptyDescription={bi(
                    locale,
                    'Deliver signed lifecycle and system events to external automation systems.',
                    'أرسل أحداث دورة الحياة والنظام الموقعة إلى الأنظمة الخارجية.',
                  )}
                  emptyAction={
                    <Button variant="primary" onClick={openAddDrawer}>
                      {bi(locale, 'Add webhook endpoint', 'إضافة نقطة Webhook')}
                    </Button>
                  }
                />
              ),
            },
            {
              value: 'metrics',
              label: bi(locale, 'Prometheus metrics export', 'تصدير قياسات Prometheus'),
              content: (
                <Card>
                  <CardHeader
                    title={bi(locale, 'Prometheus metrics scraping endpoint', 'نقطة نهاية قياسات Prometheus')}
                    subtitle={bi(
                      locale,
                      `Served on ${metricsData?.path ?? '/api/metrics'} (scope: ${metricsData?.scope ?? 'metrics:read'}).`,
                      `تعمل على المسار ${metricsData?.path ?? '/api/metrics'} (النطاق: ${metricsData?.scope ?? 'metrics:read'}).`,
                    )}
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
                          label={bi(locale, 'Enable metrics export endpoint', 'تفعيل نقطة تصدير القياسات')}
                        />
                        <Field label={bi(locale, 'Allowed scraper IP / CIDR addresses (one per line)', 'عناوين IP أو CIDR المسموح لها بالسحب')}>
                          {({ id }) => (
                            <textarea
                              id={id}
                              rows={4}
                              dir="ltr"
                              value={metricsAllowText}
                              onChange={(e) => setMetricsAllowText(e.target.value)}
                              placeholder={'127.0.0.1\n10.0.0.0/8'}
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
                      {bi(locale, 'Save metrics export', 'حفظ تصدير القياسات')}
                    </Button>
                  </CardFooter>
                </Card>
              ),
            },
            {
              value: 'error-reporting',
              label: bi(locale, 'Error telemetry (Sentry)', 'تقارير الأخطاء'),
              content: (
                <Card>
                  <CardHeader
                    title={bi(locale, 'External error reporting', 'تقارير الأخطاء الخارجية')}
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
                          label={bi(locale, 'Sentry DSN (leave empty to disable)', 'رابط DSN (اتركه فارغاً للتعطيل)')}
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
                          <Field label={bi(locale, 'Environment tag', 'وسم البيئة')}>
                            {({ id }) => (
                              <Input
                                id={id}
                                technicalLtr
                                value={sentryEnv}
                                onChange={(e) => setSentryEnv(e.target.value)}
                              />
                            )}
                          </Field>
                          <Field label={bi(locale, 'Sample rate (0.0 – 1.0)', 'معدل العينات (0.0 – 1.0)')}>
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
                      {bi(locale, 'Save error reporting', 'حفظ تقارير الأخطاء')}
                    </Button>
                    <Button
                      variant="secondary"
                      leadingIcon={<Send className="size-4" />}
                      loading={testingErrRep}
                      disabled={!errRepData || !sentryDsn.trim()}
                      onClick={() => void handleTestErrorReporting()}
                    >
                      {bi(locale, 'Send test event', 'إرسال حدث تجريبي')}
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
          ? bi(locale, 'Edit webhook endpoint', 'تعديل نقطة Webhook')
          : bi(locale, 'New webhook endpoint', 'نقطة Webhook جديدة')}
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
          <Field label={bi(locale, 'HTTPS destination URL', 'رابط الوجهة HTTPS')} required>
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
            label={bi(locale, 'Signing secret (optional on edit)', 'سر التوقيع (اختياري عند التعديل)')}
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
            label={bi(locale, 'Endpoint enabled', 'تفعيل نقطة النهاية')}
          />

          <div className="space-y-2 pt-2 border-t border-border-1">
            <div className="text-[14px] font-medium">
              {bi(locale, 'Events delivered', 'الأحداث المرسلة')}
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
        title={bi(locale, 'Delete webhook endpoint', 'حذف نقطة Webhook')}
        description={bi(
          locale,
          'Events are no longer sent to this address. This cannot be undone, but you can add it again.',
          'لن تُرسل الأحداث إلى هذا العنوان. لا يمكن التراجع، لكن يمكنك إضافته من جديد.',
        )}
        targetLabel={deleteTargetIndex === null ? '' : intData?.endpoints[deleteTargetIndex]?.url ?? ''}
        confirmLabel={t('common.delete')}
        destructive
        onConfirm={handleDeleteEndpoint}
      />
    </div>
  )
}
