import { Bell, CheckCircle2, Play, RefreshCw, Send, SlidersHorizontal } from 'lucide-react'
import { useCallback, useMemo, useState } from 'react'
import { useNavigate } from 'react-router'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Card, CardBody, CardHeader } from '../../../components/Card.tsx'
import { DataTable, type DataTableColumn } from '../../../components/DataTable.tsx'
import { Drawer } from '../../../components/Drawer.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Field } from '../../../components/Field.tsx'
import { Input } from '../../../components/Input.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { Skeleton, TableSkeleton } from '../../../components/Skeleton.tsx'
import { StatStrip, type StatItem } from '../../../components/StatStrip.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { Switch } from '../../../components/Switch.tsx'
import { Tabs } from '../../../components/Tabs.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { ApiError, apiGet, apiPost, apiPut } from '../../../lib/api-client.ts'
import { formatDateTime, formatNumber } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { useWhmPageMeta } from './hooks.ts'
import { healthCheckLabel, pick } from './i18n.ts'
import type {
  AlertDeliveryLogEntry,
  AlertResult,
  AlertRule,
  MonitoringAlertsView,
  QuietWindow,
  ServerHealthCheckId,
  WorkspacePageProps,
} from './types.ts'
import { stateLabel } from '../../../lib/state-labels.ts'

interface AlertRuleRow {
  readonly rule: AlertRule
  readonly result: AlertResult | null
}

interface NotificationChannelsView {
  readonly state: 'default' | 'saved' | 'invalid'
  readonly settings: {
    readonly recipients: readonly string[]
    readonly events: readonly string[]
    readonly webhook: { readonly url: string; readonly enabled: boolean } | null
    readonly emailMinimumSeverity?: string
    readonly telegram?: { readonly chatId: string; readonly enabled: boolean; readonly tokenSet: boolean } | null
  } | null
}

export default function AlertsPage(props: WorkspacePageProps) {
  const { title, breadcrumbs } = useWhmPageMeta(props)
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const navigate = useNavigate()

  const [saving, setSaving] = useState(false)
  const [evaluating, setEvaluating] = useState(false)
  const [testingDelivery, setTestingDelivery] = useState(false)

  const [editingRuleId, setEditingRuleId] = useState<ServerHealthCheckId | null>(null)
  const [draftEnabled, setDraftEnabled] = useState(true)
  const [draftThreshold, setDraftThreshold] = useState('')

  const [quietDrawerOpen, setQuietDrawerOpen] = useState(false)
  const [quietEnabled, setQuietEnabled] = useState(false)
  const [quietStart, setQuietStart] = useState('02:00')
  const [quietEnd, setQuietEnd] = useState('04:00')

  const alertsResource = useLiveResource<MonitoringAlertsView>(
    (signal) => apiGet<MonitoringAlertsView>('/api/server/monitoring-alerts', { signal }),
    { topics: ['state', 'job', 'host:metrics', 'host:services'] },
  )

  const notificationsResource = useLiveResource<NotificationChannelsView>(
    (signal) => apiGet<NotificationChannelsView>('/api/server/panel/notifications', { signal }),
    { topics: ['state', 'job', 'host:metrics', 'host:services'] },
  )

  const view = alertsResource.data

  const saveRulesUpdate = useCallback(async (nextRules: readonly AlertRule[], nextQuiet: QuietWindow | null) => {
    if (!view || saving) return
    setSaving(true)
    try {
      await apiPut<MonitoringAlertsView>('/api/server/monitoring-alerts', {
        rules: nextRules,
        quiet: nextQuiet,
        expectedRevision: view.revision,
      })
      pushToast({
        title: pick(locale, 'Alert rules updated', 'تم تحديث قواعد التنبيه'),
        tone: 'ok',
      })
      alertsResource.reload()
    } catch (err) {
      pushToast({
        title: pick(locale, 'Could not save alert rules', 'تعذّر حفظ قواعد التنبيه'),
        description: err instanceof ApiError ? err.message : t('states.errorDefaultBody'),
        tone: err instanceof ApiError && err.unknownOutcome ? 'warn' : 'bad',
      })
    } finally {
      setSaving(false)
    }
  }, [alertsResource, locale, pushToast, saving, t, view])

  const handleEvaluateNow = useCallback(async () => {
    if (evaluating) return
    setEvaluating(true)
    try {
      await apiPost<MonitoringAlertsView>('/api/server/monitoring-alerts/evaluate')
      pushToast({
        title: pick(locale, 'Alert evaluation completed', 'اكتمل تقييم التنبيهات'),
        tone: 'ok',
      })
      alertsResource.reload()
    } catch (err) {
      pushToast({
        title: pick(locale, 'Alert evaluation failed', 'تعذّر تقييم التنبيهات'),
        description: err instanceof ApiError ? err.message : t('states.errorDefaultBody'),
        tone: err instanceof ApiError && err.unknownOutcome ? 'warn' : 'bad',
      })
    } finally {
      setEvaluating(false)
    }
  }, [alertsResource, evaluating, locale, pushToast, t])

  const handleTestDelivery = useCallback(async () => {
    if (testingDelivery) return
    setTestingDelivery(true)
    try {
      await apiPost('/api/server/panel/notifications/test')
      pushToast({
        title: pick(locale, 'Test notification dispatched', 'تم إرسال إشعار تجريبي'),
        tone: 'ok',
      })
      alertsResource.reload()
    } catch (err) {
      pushToast({
        title: pick(locale, 'Test delivery failed', 'تعذّر إرسال الإشعار التجريبي'),
        description: err instanceof ApiError ? err.message : t('states.errorDefaultBody'),
        tone: 'bad',
      })
    } finally {
      setTestingDelivery(false)
    }
  }, [alertsResource, locale, pushToast, t, testingDelivery])

  const openRuleEditor = useCallback((rule: AlertRule) => {
    setEditingRuleId(rule.id)
    setDraftEnabled(rule.enabled)
    setDraftThreshold(rule.threshold !== null ? String(rule.threshold) : '')
  }, [])

  const openQuietEditor = useCallback(() => {
    if (!view) return
    setQuietEnabled(view.quiet !== null)
    setQuietStart(view.quiet?.start ?? '02:00')
    setQuietEnd(view.quiet?.end ?? '04:00')
    setQuietDrawerOpen(true)
  }, [view])

  const rows = useMemo<AlertRuleRow[]>(() => {
    if (!view) return []
    return view.rules.map((rule, idx) => ({
      rule,
      result: view.evaluation?.results[idx] ?? null,
    }))
  }, [view])

  const firingCount = useMemo(
    () => rows.filter(r => r.result?.state === 'firing').length,
    [rows],
  )
  const enabledCount = useMemo(
    () => rows.filter(r => r.rule.enabled).length,
    [rows],
  )

  const stats = useMemo<StatItem[]>(() => [
    {
      id: 'firing',
      label: pick(locale, 'Firing alerts', 'التنبيهات النشطة'),
      value: view ? formatNumber(firingCount, locale) : '—',
      badge: view
        ? {
            tone: firingCount > 0 ? 'bad' : 'ok',
            label: firingCount > 0 ? pick(locale, 'Firing', 'نشط') : pick(locale, 'Clear', 'سليم'),
          }
        : undefined,
    },
    {
      id: 'enabled',
      label: pick(locale, 'Enabled rules', 'القواعد المفعّلة'),
      value: view ? `${formatNumber(enabledCount, locale)} / ${formatNumber(rows.length, locale)}` : '—',
    },
    {
      id: 'channels',
      label: pick(locale, 'Delivery channels', 'قنوات التوصيل'),
      value: view ? formatNumber(view.delivery.channels.active.length, locale) : '—',
      helper: view?.delivery.channels.active.length
        ? view.delivery.channels.active.join(', ')
        : pick(locale, 'No active channels', 'لا توجد قنوات مفعّلة'),
    },
    {
      id: 'schedule',
      label: pick(locale, 'Check cadence', 'تكرار الفحص'),
      value: view ? pick(locale, '{m}m', '{m} د').replace('{m}', formatNumber(view.delivery.scheduler.everyMinutes, locale)) : '—',
      helper: view?.delivery.scheduler.lastRun ? (
        <span data-ds-ts="true">
          <Bdi>{formatDateTime(view.delivery.scheduler.lastRun.at, locale)}</Bdi>
        </span>
      ) : undefined,
    },
  ], [enabledCount, firingCount, locale, rows.length, view])

  const ruleColumns = useMemo<DataTableColumn<AlertRuleRow>[]>(() => [
    {
      id: 'rule',
      header: pick(locale, 'Rule', 'القاعدة'),
      cell: (row) => (
        <div className="min-w-0">
          <div className="font-medium text-text">{healthCheckLabel(row.rule.id, locale)}</div>
          {row.result?.evidence && (
            <div className="text-[12px] leading-[18px] text-muted font-mono truncate max-w-md">
              <Bdi>{row.result.evidence}</Bdi>
            </div>
          )}
        </div>
      ),
      sortValue: (row) => healthCheckLabel(row.rule.id, locale),
      mobileRole: 'primary',
    },
    {
      id: 'state',
      header: t('common.status'),
      cell: (row) => {
        const state = row.result?.state ?? (row.rule.enabled ? 'unavailable' : 'disabled')
        const tone =
          state === 'firing'
            ? row.result?.severity === 'critical'
              ? 'bad'
              : 'warn'
            : state === 'ok'
              ? 'ok'
              : 'neutral'
        const label =
          state === 'firing'
            ? pick(locale, 'Firing', 'نشط')
            : state === 'ok'
              ? pick(locale, 'OK', 'سليم')
              : state === 'disabled'
                ? t('common.disabled')
                : t('states.unavailable')
        return <StatusBadge tone={tone} label={label} />
      },
      sortValue: (row) => row.result?.state ?? '',
      mobileRole: 'metric',
    },
    {
      id: 'threshold',
      header: pick(locale, 'Threshold', 'الحد'),
      cell: (row) => {
        const bound = view?.bounds[row.rule.id]
        if (!bound || row.rule.threshold === null) {
          return <span className="text-[13px] text-muted">{pick(locale, 'Health state', 'حالة الفحص')}</span>
        }
        return (
          <span className="text-[13px] text-text tabular-nums">
            <Bdi>
              {bound.direction === 'above' ? '>=' : '<'} {formatNumber(row.rule.threshold, locale)}{bound.unit === 'percent' ? '%' : bound.unit === 'days' ? 'd' : ''}
            </Bdi>
          </span>
        )
      },
      mobileRole: 'secondary',
    },
    {
      id: 'since',
      header: pick(locale, 'Firing since', 'نشط منذ'),
      cell: (row) => (
        <span className="text-[12px] text-muted tabular-nums" data-ds-ts="true">
          {row.result?.firstFiredAt ? <Bdi>{formatDateTime(row.result.firstFiredAt, locale)}</Bdi> : '—'}
        </span>
      ),
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: (row) => (
        <div className="inline-flex items-center gap-2">
          {row.result?.state === 'firing' && (
            <Button
              variant="secondary"
              size="sm"
              leadingIcon={<CheckCircle2 className="size-3.5" />}
              disabled={evaluating}
              onClick={() => {
                void handleEvaluateNow()
              }}
            >
              {pick(locale, 'Re-check', 'إعادة فحص')}
            </Button>
          )}
          <Button
            variant="ghost"
            size="sm"
            leadingIcon={<SlidersHorizontal className="size-3.5" />}
            onClick={() => openRuleEditor(row.rule)}
          >
            {t('common.edit')}
          </Button>
        </div>
      ),
    },
  ], [evaluating, handleEvaluateNow, locale, openRuleEditor, t, view?.bounds])

  const logColumns = useMemo<DataTableColumn<AlertDeliveryLogEntry>[]>(() => [
    {
      id: 'at',
      header: pick(locale, 'Timestamp', 'الوقت'),
      cell: (row) => (
        <span className="text-[13px] text-text-2 tabular-nums" data-ds-ts="true">
          <Bdi>{formatDateTime(row.at, locale)}</Bdi>
        </span>
      ),
      sortValue: (row) => row.at,
      mobileRole: 'secondary',
    },
    {
      id: 'kind',
      header: pick(locale, 'Notice', 'الإشعار'),
      cell: (row) => (
        <div className="min-w-0">
          <div className="font-medium text-text">
            {row.ruleId ? healthCheckLabel(row.ruleId, locale) : row.kind}
          </div>
          <div className="text-[12px] text-muted font-mono">
            <Bdi>{row.kind}</Bdi> · <Bdi>{row.channel ?? 'none'}</Bdi>
          </div>
        </div>
      ),
      mobileRole: 'primary',
    },
    {
      id: 'result',
      header: t('common.status'),
      cell: (row) => (
        <StatusBadge
          tone={row.result === 'sent' ? 'ok' : row.result === 'no_channel' ? 'neutral' : 'bad'}
          label={stateLabel(locale, row.result)}
        />
      ),
      mobileRole: 'metric',
    },
    {
      id: 'error',
      header: pick(locale, 'Detail', 'التفاصيل'),
      cell: (row) => (
        <span className="text-[12px] font-mono text-muted">
          {row.error ? <Bdi>{row.error}</Bdi> : row.status !== null ? `HTTP ${row.status}` : '—'}
        </span>
      ),
    },
  ], [locale, t])

  const activeBound = editingRuleId ? view?.bounds[editingRuleId] ?? null : null

  return (
    <div className="space-y-6">
      <PageHeader
        title={title}
        breadcrumbs={breadcrumbs}
        statusPill={
          view?.quiet ? (
            <StatusBadge tone="info" label={pick(locale, 'Quiet: {s}-{e} UTC', 'فترة الهدوء: {s}-{e} UTC').replace('{s}', view.quiet.start).replace('{e}', view.quiet.end)} />
          ) : undefined
        }
        primaryAction={{
          label: pick(locale, 'Evaluate now', 'تقييم الآن'),
          icon: <Play className="size-4" />,
          disabled: evaluating || !view,
          onClick: () => {
            void handleEvaluateNow()
          },
        }}
        secondaryActions={[
          {
            id: 'quiet-window',
            label: pick(locale, 'Quiet window', 'فترة الهدوء'),
            icon: <Bell className="size-4" />,
            onSelect: openQuietEditor,
          },
          {
            id: 'test-delivery',
            label: pick(locale, 'Send test notification', 'إرسال إشعار تجريبي'),
            icon: <Send className="size-4" />,
            disabled: testingDelivery,
            onSelect: () => {
              void handleTestDelivery()
            },
          },
          {
            id: 'refresh',
            label: t('common.refresh'),
            icon: <RefreshCw className="size-4" />,
            onSelect: alertsResource.reload,
          },
        ]}
      />

      {alertsResource.error && (
        <ErrorState
          message={alertsResource.error.message}
          unknownOutcome={alertsResource.error instanceof ApiError ? alertsResource.error.unknownOutcome : false}
          onRetry={alertsResource.reload}
        />
      )}

      {alertsResource.loading && !view ? (
        <div className="space-y-6" aria-busy="true">
          <div className="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-4 gap-4">
            <Skeleton heightClass="h-28" />
            <Skeleton heightClass="h-28" />
            <Skeleton heightClass="h-28" />
            <Skeleton heightClass="h-28" />
          </div>
          <TableSkeleton rows={6} columns={5} />
        </div>
      ) : view ? (
        <>

          <Tabs
            items={[
              {
                value: 'rules',
                label: pick(locale, 'Alert rules', 'قواعد التنبيه'),
                content: (
                  <DataTable
                    rows={rows}
                    columns={ruleColumns}
                    getRowId={(r) => r.rule.id}
                    getRowLabel={(r) => healthCheckLabel(r.rule.id, locale)}
                    pageSize={25}
                  />
                ),
              },
              {
                value: 'channels',
                label: pick(locale, 'Delivery channels', 'قنوات التوصيل'),
                content: (
                  <div className="grid grid-cols-1 lg:grid-cols-2 gap-6">
                    <Card>
                      <CardHeader
                        title={pick(locale, 'Configured channels', 'القنوات المضبوطة')}
                        actions={
                          <Button variant="secondary" size="sm" onClick={() => navigate('/whm/panel/notifications')}>
                            {pick(locale, 'Configure notifications', 'إعداد الإشعارات')}
                          </Button>
                        }
                      />
                      <CardBody className="space-y-3 text-[14px] leading-[22px]">
                        <div className="flex items-center justify-between gap-2">
                          <span className="text-text-2">{pick(locale, 'Monitoring alert event', 'حدث تنبيهات المراقبة')}</span>
                          <StatusBadge
                            tone={view.delivery.channels.alerts ? 'ok' : 'warn'}
                            label={view.delivery.channels.alerts ? t('common.enabled') : t('common.disabled')}
                          />
                        </div>
                        <div className="flex items-center justify-between gap-2">
                          <span className="text-text-2">{pick(locale, 'Email recipients', 'مستلمو البريد')}</span>
                          <span className="font-mono text-text tabular-nums">
                            {formatNumber(view.delivery.channels.email, locale)}
                          </span>
                        </div>
                        <div className="flex items-center justify-between gap-2">
                          <span className="text-text-2">{pick(locale, 'Signed HTTPS webhook', 'خطاف الويب الموقّع')}</span>
                          <StatusBadge
                            tone={view.delivery.channels.webhook ? 'ok' : 'neutral'}
                            label={view.delivery.channels.webhook ? t('common.enabled') : t('common.disabled')}
                          />
                        </div>
                        {notificationsResource.data?.settings?.telegram && (
                          <div className="flex items-center justify-between gap-2">
                            <span className="text-text-2">Telegram</span>
                            <StatusBadge
                              tone={notificationsResource.data.settings.telegram.enabled ? 'ok' : 'neutral'}
                              label={notificationsResource.data.settings.telegram.enabled ? t('common.enabled') : t('common.disabled')}
                            />
                          </div>
                        )}
                      </CardBody>
                    </Card>

                    <Card>
                      <CardHeader
                        title={pick(locale, 'Quiet window (UTC)', 'فترة الهدوء (UTC)')}
                        actions={
                          <Button variant="secondary" size="sm" onClick={openQuietEditor}>
                            {t('common.edit')}
                          </Button>
                        }
                      />
                      <CardBody className="space-y-3">
                        {view.quiet ? (
                          <p className="text-[14px] leading-[22px] text-text">
                            {pick(locale, 'Alert deliveries are held between {start} and {end} UTC.', 'يتم تأجيل إرسال التنبيهات بين {start} و {end} بالتوقيت العالمي.')
                              .replace('{start}', view.quiet.start)
                              .replace('{end}', view.quiet.end)}
                          </p>
                        ) : (
                          <p className="text-[14px] leading-[22px] text-muted">
                            {pick(locale, 'No quiet window configured; alerts dispatch immediately on evaluation.', 'لا توجد فترة هدوء مضبوطة؛ تُرسل التنبيهات فور التقييم.')}
                          </p>
                        )}
                        <Button
                          variant="secondary"
                          size="sm"
                          leadingIcon={<Send className="size-4" />}
                          loading={testingDelivery}
                          onClick={() => {
                            void handleTestDelivery()
                          }}
                        >
                          {pick(locale, 'Send test notification', 'إرسال إشعار تجريبي')}
                        </Button>
                      </CardBody>
                    </Card>
                  </div>
                ),
              },
              {
                value: 'log',
                label: pick(locale, 'Delivery log', 'سجل التوصيل'),
                content: (
                  <DataTable
                    rows={view.delivery.log}
                    columns={logColumns}
                    getRowId={(r) => `${r.noticeId}-${r.at}-${r.channel ?? 'none'}-${r.attempt}`}
                    getRowLabel={(r) => `${r.noticeId} ${r.kind} ${r.result}`}
                    emptyTitle={pick(locale, 'No delivery attempts recorded', 'لا توجد محاولات توصيل مسجلة')}
                    emptyDescription={pick(locale, 'Dispatched alert and test notifications appear here.', 'تظهر التنبيهات المرسلة والإشعارات التجريبية هنا.')}
                    pageSize={25}
                  />
                ),
              },
            ]}
          />
          <StatStrip items={stats} />
        </>
      ) : null}

      <Drawer
        open={editingRuleId !== null}
        onOpenChange={(open) => {
          if (!open) setEditingRuleId(null)
        }}
        title={editingRuleId ? healthCheckLabel(editingRuleId, locale) : ''}
        description={pick(locale, 'Adjust rule state and firing threshold.', 'تعديل حالة القاعدة وحد التفعيل.')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setEditingRuleId(null)} disabled={saving}>
              {t('common.cancel')}
            </Button>
            <Button
              variant="primary"
              loading={saving}
              onClick={() => {
                if (!view || !editingRuleId) return
                const bound = view.bounds[editingRuleId]
                const nextThreshold = bound ? Number(draftThreshold) : null
                if (bound && (!Number.isFinite(nextThreshold) || (nextThreshold as number) < bound.min || (nextThreshold as number) > bound.max)) {
                  pushToast({
                    title: pick(locale, 'Invalid threshold', 'قيمة الحد غير صالحة'),
                    description: `${bound.min} - ${bound.max}`,
                    tone: 'bad',
                  })
                  return
                }
                const nextRules = view.rules.map(r =>
                  r.id === editingRuleId ? { ...r, enabled: draftEnabled, threshold: nextThreshold } : r,
                )
                void saveRulesUpdate(nextRules, view.quiet).then(() => setEditingRuleId(null))
              }}
            >
              {t('common.save')}
            </Button>
          </>
        }
      >
        <div className="ds-form">
          <Switch
            checked={draftEnabled}
            onCheckedChange={setDraftEnabled}
            label={pick(locale, 'Enable alert rule', 'تفعيل قاعدة التنبيه')}
          />
          {activeBound && (
            <Field
              label={pick(locale, 'Threshold ({unit})', 'الحد ({unit})').replace('{unit}', activeBound.unit)}
              hint={`${activeBound.min} - ${activeBound.max}`}
            >
              {({ id }) => (
                <Input
                  id={id}
                  type="number"
                  min={activeBound.min}
                  max={activeBound.max}
                  step={activeBound.decimals === 1 ? '0.1' : '1'}
                  value={draftThreshold}
                  onChange={(e) => setDraftThreshold(e.target.value)}
                  technicalLtr
                />
              )}
            </Field>
          )}
        </div>
      </Drawer>

      <Drawer
        open={quietDrawerOpen}
        onOpenChange={setQuietDrawerOpen}
        title={pick(locale, 'Quiet window (UTC)', 'فترة الهدوء (UTC)')}
        description={pick(locale, 'Suppress alert dispatches during scheduled maintenance hours.', 'كتم إرسال التنبيهات خلال ساعات الصيانة المجدولة.')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setQuietDrawerOpen(false)} disabled={saving}>
              {t('common.cancel')}
            </Button>
            <Button
              variant="primary"
              loading={saving}
              onClick={() => {
                if (!view) return
                const nextQuiet = quietEnabled ? { start: quietStart, end: quietEnd } : null
                void saveRulesUpdate(view.rules, nextQuiet).then(() => setQuietDrawerOpen(false))
              }}
            >
              {t('common.save')}
            </Button>
          </>
        }
      >
        <div className="ds-form">
          <Switch
            checked={quietEnabled}
            onCheckedChange={setQuietEnabled}
            label={pick(locale, 'Enable quiet window', 'تفعيل فترة الهدوء')}
          />
          {quietEnabled && (
            <>
              <Field label={pick(locale, 'Start (HH:MM UTC)', 'البداية (HH:MM UTC)')}>
                {({ id }) => (
                  <Input
                    id={id}
                    value={quietStart}
                    onChange={(e) => setQuietStart(e.target.value)}
                    placeholder="02:00"
                    technicalLtr
                  />
                )}
              </Field>
              <Field label={pick(locale, 'End (HH:MM UTC)', 'النهاية (HH:MM UTC)')}>
                {({ id }) => (
                  <Input
                    id={id}
                    value={quietEnd}
                    onChange={(e) => setQuietEnd(e.target.value)}
                    placeholder="04:00"
                    technicalLtr
                  />
                )}
              </Field>
            </>
          )}
        </div>
      </Drawer>
    </div>
  )
}
