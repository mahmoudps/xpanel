import { ExternalLink, RefreshCw, Wrench } from 'lucide-react'
import { useCallback, useMemo, useState } from 'react'
import { useNavigate } from 'react-router'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Card, CardBody, CardHeader } from '../../../components/Card.tsx'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { DataTable, type DataTableColumn } from '../../../components/DataTable.tsx'
import { Dialog } from '../../../components/Dialog.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { TableSkeleton } from '../../../components/Skeleton.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { Tabs } from '../../../components/Tabs.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { ApiError, apiGet, apiPost } from '../../../lib/api-client.ts'
import { formatDateTime, formatNumber } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { useWhmPageMeta } from './hooks.ts'
import { pick } from './i18n.ts'
import type {
  ConfigurationHealthView,
  RepairDiagnostic,
  RepairPreview,
  RepairReport,
  WorkspacePageProps,
} from './types.ts'
import { stateLabel } from '../../../lib/state-labels.ts'

export default function RepairCenterPage(props: WorkspacePageProps) {
  const { title, breadcrumbs } = useWhmPageMeta(props)
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const navigate = useNavigate()

  const [previewTarget, setPreviewTarget] = useState<RepairDiagnostic | null>(null)
  const [previewData, setPreviewData] = useState<RepairPreview | null>(null)
  const [previewLoading, setPreviewLoading] = useState(false)
  const [previewError, setPreviewError] = useState<string | null>(null)
  const [acceptRemovals, setAcceptRemovals] = useState(false)
  const [runningRepair, setRunningRepair] = useState(false)

  const [configTarget, setConfigTarget] = useState<{ readonly token: string; readonly path: string } | null>(null)

  const diagResource = useLiveResource<RepairReport>(
    (signal) => apiGet<RepairReport>('/api/server/repair/diagnostics', { signal }),
    { topics: ['state', 'job', 'host:services'], deps: [locale] },
  )

  const configResource = useLiveResource<ConfigurationHealthView>(
    (signal) => apiGet<ConfigurationHealthView>('/api/server/configuration-health', { signal }),
    { topics: ['state', 'job', 'host:services'] },
  )

  const scanAll = useCallback(() => {
    diagResource.reload()
    configResource.reload()
  }, [configResource, diagResource])

  const openRepairPreview = useCallback(async (diag: RepairDiagnostic) => {
    if (!diagResource.data) return
    setPreviewTarget(diag)
    setPreviewData(null)
    setPreviewError(null)
    setAcceptRemovals(false)
    setPreviewLoading(true)
    try {
      const res = await apiPost<RepairPreview>('/api/server/repair/preview', {
        repairId: diag.repair.id,
        expectedRevision: diagResource.data.revision,
      })
      setPreviewData(res)
    } catch (err) {
      setPreviewError(err instanceof Error ? err.message : t('states.errorDefaultBody'))
    } finally {
      setPreviewLoading(false)
    }
  }, [diagResource.data, t])

  const handleRunRepair = useCallback(async () => {
    if (!diagResource.data || !previewTarget || !previewData || runningRepair) return
    setRunningRepair(true)
    try {
      const body: Record<string, unknown> = {
        repairId: previewData.repairId,
        expectedRevision: diagResource.data.revision,
      }
      if (previewData.remove.length > 0 && previewData.repairId === 'apt-fix-broken') {
        body.acceptRemovals = true
        body.expectedRemovals = previewData.removalFingerprint
      }
      const res = await apiPost<{ readonly job?: { readonly id: string; readonly referenceCode: string | null } }>(
        '/api/server/repair/run',
        body,
      )
      pushToast({
        title: pick(locale, 'Repair job submitted', 'تم إرسال مهمة الإصلاح'),
        description: res.job?.referenceCode ?? res.job?.id,
        tone: 'ok',
      })
      setPreviewTarget(null)
      scanAll()
    } catch (err) {
      pushToast({
        title: pick(locale, 'Repair submission failed', 'تعذّر بدء الإصلاح'),
        description: err instanceof ApiError ? err.message : t('states.errorDefaultBody'),
        tone: err instanceof ApiError && err.unknownOutcome ? 'warn' : 'bad',
      })
    } finally {
      setRunningRepair(false)
    }
  }, [diagResource.data, locale, previewData, previewTarget, pushToast, runningRepair, scanAll, t])

  const handleRepairConfigTarget = useCallback(async () => {
    const view = configResource.data
    if (!view || !view.revision || !view.generation || !configTarget) return
    await apiPost('/api/server/configuration-health/repair', {
      target: configTarget.token,
      expectedRevision: view.revision,
      expectedGenerationId: view.generation.id,
      expectedGenerationChecksum: view.generation.checksum,
      confirmation: 'REPAIR CONFIGURATION',
    })
    pushToast({
      title: pick(locale, 'Configuration file repaired', 'تم إصلاح ملف الإعدادات'),
      description: configTarget.path,
      tone: 'ok',
    })
    configResource.reload()
  }, [configResource, configTarget, locale, pushToast])

  const diagColumns = useMemo<DataTableColumn<RepairDiagnostic>[]>(() => [
    {
      id: 'id',
      header: pick(locale, 'Diagnostic', 'التشخيص'),
      cell: (row) => (
        <div className="min-w-0">
          <div className="font-mono text-[13px] leading-[20px] font-semibold text-text">
            <Bdi>{row.id}</Bdi>
          </div>
          <div className="text-[12px] text-muted">{stateLabel(locale, row.area)}</div>
        </div>
      ),
      sortValue: (row) => row.id,
      mobileRole: 'primary',
    },
    {
      id: 'state',
      header: t('common.status'),
      cell: (row) => (
        <StatusBadge
          tone={row.state === 'ok' ? 'ok' : row.state === 'problem' ? 'bad' : 'neutral'}
          label={row.state === 'ok' ? pick(locale, 'Healthy', 'سليم') : row.state === 'problem' ? pick(locale, 'Problem', 'مشكلة') : t('states.unavailable')}
        />
      ),
      sortValue: (row) => row.state,
      mobileRole: 'metric',
    },
    {
      id: 'cause',
      header: pick(locale, 'Finding', 'النتيجة'),
      cell: (row) => <span className="text-[13px] leading-[20px] text-text-2">{row.cause}</span>,
      mobileRole: 'secondary',
    },
    {
      id: 'action',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: (row) => {
        if (!row.repair.available) {
          return <span className="text-[12px] text-muted">{row.repair.reason ? stateLabel(locale, row.repair.reason) : '—'}</span>
        }
        if (row.repair.kind === 'existing-workflow' && row.repair.href) {
          return (
            <Button
              variant="secondary"
              size="sm"
              trailingIcon={<ExternalLink className="size-3.5" />}
              onClick={() => navigate(row.repair.href!)}
            >
              {pick(locale, 'Open workflow', 'فتح المسار')}
            </Button>
          )
        }
        return (
          <Button
            variant="primary"
            size="sm"
            leadingIcon={<Wrench className="size-3.5" />}
            onClick={() => {
              void openRepairPreview(row)
            }}
          >
            {pick(locale, 'Preview & repair', 'معاينة وإصلاح')}
          </Button>
        )
      },
    },
  ], [locale, navigate, openRepairPreview, t])

  const driftColumns = useMemo<DataTableColumn<ConfigurationHealthView['targets'][number]>[]>(() => [
    {
      id: 'path',
      header: pick(locale, 'Managed file path', 'مسار الملف المدار'),
      cell: (row) => (
        <span className="font-mono text-[13px] text-text break-all">
          <Bdi>{row.path}</Bdi>
        </span>
      ),
      sortValue: (row) => row.path,
      mobileRole: 'primary',
    },
    {
      id: 'reason',
      header: pick(locale, 'Drift reason', 'سبب الانحراف'),
      cell: (row) => <StatusBadge tone="warn" label={row.reason} />,
      mobileRole: 'metric',
    },
    {
      id: 'action',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: (row) => (
        <Button
          variant="primary"
          size="sm"
          disabled={!configResource.data?.canRepair}
          onClick={() => setConfigTarget({ token: row.token, path: row.path })}
        >
          {pick(locale, 'Repair file', 'إصلاح الملف')}
        </Button>
      ),
    },
  ], [configResource.data?.canRepair, locale, t])

  const problemCount = (diagResource.data?.diagnostics ?? []).filter(d => d.state === 'problem').length

  return (
    <div className="space-y-6">
      <PageHeader
        title={title}
        breadcrumbs={breadcrumbs}
        statusPill={
          diagResource.data ? (
            <StatusBadge
              tone={problemCount > 0 ? 'bad' : 'ok'}
              label={
                problemCount > 0
                  ? pick(locale, '{count} issues detected', 'تم رصد {count} مشكلات').replace('{count}', formatNumber(problemCount, locale))
                  : pick(locale, 'System clean', 'النظام سليم')
              }
            />
          ) : undefined
        }
        primaryAction={{
          label: pick(locale, 'Scan now', 'فحص الآن'),
          icon: <RefreshCw className="size-4" />,
          disabled: diagResource.loading || configResource.loading,
          onClick: scanAll,
        }}
      />

      <Tabs
        items={[
          {
            value: 'system',
            label: pick(locale, 'Package & service diagnostics', 'تشخيص الحزم والخدمات'),
            content: (
              <div className="space-y-4">
                {diagResource.error && (
                  <ErrorState
                    message={diagResource.error.message}
                    unknownOutcome={diagResource.error instanceof ApiError ? diagResource.error.unknownOutcome : false}
                    onRetry={diagResource.reload}
                  />
                )}
                {diagResource.loading && !diagResource.data ? (
                  <TableSkeleton rows={5} columns={4} />
                ) : (
                  <DataTable
                    rows={diagResource.data?.diagnostics ?? []}
                    columns={diagColumns}
                    getRowId={(r) => r.id}
                    getRowLabel={(r) => `${r.id} ${r.cause}`}
                    toolbarExtra={
                      diagResource.data?.observedAt ? (
                        <span className="text-[12px] text-muted tabular-nums" data-ds-ts="true">
                          <Bdi>{formatDateTime(diagResource.data.observedAt, locale)}</Bdi>
                        </span>
                      ) : undefined
                    }
                    pageSize={25}
                  />
                )}
              </div>
            ),
          },
          {
            value: 'configuration',
            label: pick(locale, 'Configuration drift', 'انحراف الإعدادات'),
            content: (
              <div className="space-y-4">
                {configResource.error && (
                  <ErrorState
                    message={configResource.error.message}
                    onRetry={configResource.reload}
                  />
                )}
                {configResource.loading && !configResource.data ? (
                  <TableSkeleton rows={4} columns={3} />
                ) : configResource.data ? (
                  <>
                    <Card>
                      <CardHeader
                        title={pick(locale, 'Generation & config tests', 'الجيل واختبارات الإعدادات')}
                        subtitle={
                          configResource.data.generation
                            ? pick(locale, 'Generation #{id} · {files} managed files', 'الجيل #{id} · {files} ملفًا مدارًا')
                                .replace('{id}', formatNumber(configResource.data.generation.id, locale))
                                .replace('{files}', formatNumber(configResource.data.managedFiles ?? 0, locale))
                            : undefined
                        }
                        actions={
                          <StatusBadge
                            tone={configResource.data.drift === 'clean' ? 'ok' : configResource.data.drift === 'drift' ? 'warn' : 'neutral'}
                            label={stateLabel(locale, configResource.data.drift)}
                          />
                        }
                      />
                      <CardBody className="flex flex-wrap items-center gap-2">
                        {configResource.data.tests.map((test) => (
                          <StatusBadge
                            key={test.name}
                            tone={test.state === 'passed' ? 'ok' : test.state === 'failed' ? 'bad' : 'neutral'}
                            label={`${test.name}: ${stateLabel(locale, test.state)}`}
                          />
                        ))}
                        {!configResource.data.canRepair && (
                          <span className="text-[13px] text-muted">
                            {stateLabel(locale, configResource.data.repairReason)}
                          </span>
                        )}
                      </CardBody>
                    </Card>

                    <DataTable
                      rows={configResource.data.targets}
                      columns={driftColumns}
                      getRowId={(r) => r.token}
                      getRowLabel={(r) => r.path}
                      emptyTitle={pick(locale, 'No configuration drift', 'لا يوجد انحراف في الإعدادات')}
                      emptyDescription={pick(locale, 'All managed files match the active generation.', 'جميع الملفات المدارة مطابقة للجيل النشط.')}
                      pageSize={25}
                    />
                  </>
                ) : null}
              </div>
            ),
          },
        ]}
      />

      <Dialog
        open={previewTarget !== null}
        onOpenChange={(open) => {
          if (!open && !runningRepair) setPreviewTarget(null)
        }}
        title={previewTarget ? previewTarget.id : ''}
        description={previewTarget?.cause}
        footer={
          <>
            <Button variant="secondary" onClick={() => setPreviewTarget(null)} disabled={runningRepair}>
              {t('common.cancel')}
            </Button>
            <Button
              variant="primary"
              loading={runningRepair}
              disabled={
                runningRepair ||
                previewLoading ||
                !previewData ||
                previewData.state !== 'ready' ||
                (previewData.remove.length > 0 && !acceptRemovals)
              }
              onClick={() => {
                void handleRunRepair()
              }}
            >
              {pick(locale, 'Run repair', 'تنفيذ الإصلاح')}
            </Button>
          </>
        }
      >
        <div className="space-y-4">
          {previewLoading && (
            <p className="text-[14px] text-muted">{t('common.loading')}</p>
          )}
          {previewError && <ErrorState message={previewError} />}
          {previewData && (
            <div className="space-y-3 text-[13px] leading-[20px]">
              <div className="flex flex-wrap gap-2">
                <StatusBadge
                  tone={previewData.state === 'ready' ? 'ok' : 'warn'}
                  label={previewData.state === 'ready' ? pick(locale, 'Preview ready', 'المعاينة جاهزة') : (previewData.reason ? stateLabel(locale, previewData.reason) : t('states.unavailable'))}
                />
                <span className="text-muted">
                  {pick(locale, 'Install: {i} · Configure: {c} · Remove: {r}', 'تثبيت: {i} · ضبط: {c} · إزالة: {r}')
                    .replace('{i}', formatNumber(previewData.counts.install, locale))
                    .replace('{c}', formatNumber(previewData.counts.configure, locale))
                    .replace('{r}', formatNumber(previewData.counts.remove, locale))}
                </span>
              </div>

              {previewData.remove.length > 0 && (
                <div className="rounded-control border border-bad-line bg-bad-soft p-3 space-y-2">
                  <div className="font-semibold text-bad">
                    {pick(locale, 'Packages scheduled for removal', 'حزم مجدولة للإزالة')}
                  </div>
                  <div className="font-mono text-[12px] text-text break-all">
                    <Bdi>{previewData.remove.join(', ')}</Bdi>
                  </div>
                  <label className="flex items-center gap-2 cursor-pointer min-h-[44px] sm:min-h-0">
                    <input
                      type="checkbox"
                      checked={acceptRemovals}
                      onChange={(e) => setAcceptRemovals(e.target.checked)}
                      className="size-4 accent-accent cursor-pointer"
                    />
                    <span className="text-text font-medium">
                      {pick(locale, 'I have reviewed and accept these package removals.', 'لقد راجعت وأوافق على إزالة هذه الحزم.')}
                    </span>
                  </label>
                </div>
              )}

              {previewData.evidence && (
                <pre className="rounded-control bg-code text-code-text p-3 font-mono text-[12px] leading-[18px] overflow-x-auto max-h-56 whitespace-pre-wrap">
                  <Bdi>{previewData.evidence}</Bdi>
                </pre>
              )}
            </div>
          )}
        </div>
      </Dialog>

      <ConfirmDialog
        open={configTarget !== null}
        onOpenChange={(open) => {
          if (!open) setConfigTarget(null)
        }}
        title={pick(locale, 'Repair drifted configuration file', 'إصلاح ملف الإعدادات المنحرف')}
        description={pick(
          locale,
          'Type REPAIR CONFIGURATION to restore this managed file from the active verified generation.',
          'اكتب REPAIR CONFIGURATION لاستعادة هذا الملف المدار من الجيل النشط الموثّق.',
        )}
        targetLabel="REPAIR CONFIGURATION"
        requireTypedTarget
        confirmLabel={pick(locale, 'Repair file', 'إصلاح الملف')}
        onConfirm={handleRepairConfigTarget}
      />
    </div>
  )
}
