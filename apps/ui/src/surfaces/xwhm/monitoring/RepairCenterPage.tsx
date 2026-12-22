import { ExternalLink, RefreshCw, Wrench } from 'lucide-react'
import { useCallback, useMemo, useState } from 'react'
import { useNavigate } from 'react-router'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Card, CardBody, CardHeader } from '../../../components/Card.tsx'
import { DataTable, type DataTableColumn, type RowAction } from '../../../components/DataTable.tsx'
import { Dialog } from '../../../components/Dialog.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { TableSkeleton } from '../../../components/Skeleton.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { Tabs } from '../../../components/Tabs.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { ApiError, apiGet, apiPost } from '../../../lib/api-client.ts'
import { formatDateTime, formatNumber } from '../../../lib/formatters.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { useWhmPageMeta } from './hooks.ts'
import type {
  ConfigurationHealthView,
  RepairDiagnostic,
  RepairPreview,
  RepairReport,
  WorkspacePageProps,
} from './types.ts'
import { stateLabel } from '../../../lib/state-labels.ts'
import './messages.ts'

export default function RepairCenterPage(props: WorkspacePageProps) {
  const { title, breadcrumbs } = useWhmPageMeta(props)
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const navigate = useNavigate()

  const [previewTarget, setPreviewTarget] = useState<RepairDiagnostic | null>(null)
  const [previewData, setPreviewData] = useState<RepairPreview | null>(null)
  const [previewLoading, setPreviewLoading] = useState(false)
  const [previewError, setPreviewError] = useState<string | null>(null)
  const [runningRepair, setRunningRepair] = useState(false)

  const [repairingToken, setRepairingToken] = useState<string | null>(null)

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
        title: translate(locale, 'xwhmMonitoring.repairCenter.repairJobSubmitted'),
        description: res.job?.referenceCode ?? res.job?.id,
        tone: 'ok',
      })
      setPreviewTarget(null)
      scanAll()
    } catch (err) {
      pushToast({
        title: translate(locale, 'xwhmMonitoring.repairCenter.repairSubmissionFailed'),
        description: err instanceof ApiError ? err.message : t('states.errorDefaultBody'),
        tone: err instanceof ApiError && err.unknownOutcome ? 'warn' : 'bad',
      })
    } finally {
      setRunningRepair(false)
    }
  }, [diagResource.data, locale, previewData, previewTarget, pushToast, runningRepair, scanAll, t])

  const handleRepairConfigTarget = useCallback(async (target: { readonly token: string; readonly path: string }) => {
    const view = configResource.data
    if (!view || !view.revision || !view.generation) return
    setRepairingToken(target.token)
    try {
      await apiPost('/api/server/configuration-health/repair', {
        target: target.token,
        expectedRevision: view.revision,
        expectedGenerationId: view.generation.id,
        expectedGenerationChecksum: view.generation.checksum,
      })
      pushToast({
        title: translate(locale, 'xwhmMonitoring.repairCenter.configurationFileRepaired'),
        description: target.path,
        tone: 'ok',
      })
      configResource.reload()
    } catch (err) {
      pushToast({
        title: translate(locale, 'xwhmMonitoring.repairCenter.couldNotRepairFile'),
        description: err instanceof ApiError ? err.message : t('states.errorDefaultBody'),
        tone: err instanceof ApiError && err.unknownOutcome ? 'warn' : 'bad',
      })
    } finally {
      setRepairingToken(null)
    }
  }, [configResource, locale, pushToast, t])

  const diagColumns = useMemo<DataTableColumn<RepairDiagnostic>[]>(() => [
    {
      id: 'id',
      header: translate(locale, 'xwhmMonitoring.repairCenter.diagnostic'),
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
          label={row.state === 'ok' ? translate(locale, 'xwhmMonitoring.common.healthy') : row.state === 'problem' ? translate(locale, 'xwhmMonitoring.common.problem') : t('states.unavailable')}
        />
      ),
      sortValue: (row) => row.state,
      mobileRole: 'metric',
    },
    {
      id: 'cause',
      header: translate(locale, 'xwhmMonitoring.repairCenter.finding'),
      cell: (row) => <span className="text-[13px] leading-[20px] text-text-2">{row.cause}</span>,
      mobileRole: 'secondary',
    },
  ], [locale, t])

  const diagActions = useMemo<RowAction<RepairDiagnostic>[]>(() => [
    {
      id: 'repair',
      action: (row) => {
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
              {translate(locale, 'xwhmMonitoring.repairCenter.openWorkflow')}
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
            {translate(locale, 'xwhmMonitoring.repairCenter.previewRepair')}
          </Button>
        )
      },
    },
  ], [locale, navigate, openRepairPreview])

  const driftColumns = useMemo<DataTableColumn<ConfigurationHealthView['targets'][number]>[]>(() => [
    {
      id: 'path',
      header: translate(locale, 'xwhmMonitoring.repairCenter.managedFilePath'),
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
      header: translate(locale, 'xwhmMonitoring.repairCenter.driftReason'),
      cell: (row) => <StatusBadge tone="warn" label={stateLabel(locale, row.reason)} />,
      mobileRole: 'metric',
    },
  ], [locale])

  const driftActions = useMemo<RowAction<ConfigurationHealthView['targets'][number]>[]>(() => [
    {
      id: 'repair',
      action: (row) => (
        <Button
          variant="primary"
          size="sm"
          loading={repairingToken === row.token}
          disabled={!configResource.data?.canRepair || repairingToken !== null}
          onClick={() => { void handleRepairConfigTarget(row) }}
        >
          {translate(locale, 'xwhmMonitoring.repairCenter.repairFile')}
        </Button>
      ),
    },
  ], [configResource.data?.canRepair, handleRepairConfigTarget, locale, repairingToken])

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
                  ? translate(locale, 'xwhmMonitoring.repairCenter.countIssuesDetected').replace('{count}', formatNumber(problemCount, locale))
                  : translate(locale, 'xwhmMonitoring.repairCenter.systemClean')
              }
            />
          ) : undefined
        }
        primaryAction={{
          label: translate(locale, 'xwhmMonitoring.repairCenter.scanNow'),
          icon: <RefreshCw className="size-4" />,
          disabled: diagResource.loading || configResource.loading,
          onClick: scanAll,
        }}
      />

      <Tabs
        items={[
          {
            value: 'system',
            label: translate(locale, 'xwhmMonitoring.repairCenter.packageServiceDiagnostics'),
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
                    rowActions={diagActions}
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
            label: translate(locale, 'xwhmMonitoring.repairCenter.configurationDrift'),
            content: (
              <div className="space-y-6">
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
                        title={translate(locale, 'xwhmMonitoring.repairCenter.generationConfigTests')}
                        subtitle={
                          configResource.data.generation
                            ? translate(locale, 'xwhmMonitoring.repairCenter.generationIdFilesManagedFiles')
                                .replace('{id}', String(configResource.data.generation.id))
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
                      {(configResource.data.tests.length > 0 || !configResource.data.canRepair) && (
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
                      )}
                    </Card>

                    <DataTable
                      rows={configResource.data.targets}
                      columns={driftColumns}
                      rowActions={driftActions}
                      getRowId={(r) => r.token}
                      getRowLabel={(r) => r.path}
                      emptyTitle={translate(locale, 'xwhmMonitoring.repairCenter.noConfigurationDrift')}
                      emptyDescription={translate(locale, 'xwhmMonitoring.repairCenter.allManagedFilesMatchActive')}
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
              variant={previewData?.remove.length ? 'danger' : 'primary'}
              loading={runningRepair}
              disabled={
                runningRepair ||
                previewLoading ||
                !previewData ||
                previewData.state !== 'ready'
              }
              onClick={() => {
                void handleRunRepair()
              }}
            >
              {translate(locale, 'xwhmMonitoring.repairCenter.runRepair')}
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
                  label={previewData.state === 'ready' ? translate(locale, 'xwhmMonitoring.repairCenter.previewReady') : (previewData.reason ? stateLabel(locale, previewData.reason) : t('states.unavailable'))}
                />
                <span className="text-muted">
                  {translate(locale, 'xwhmMonitoring.repairCenter.installIConfigureCRemove')
                    .replace('{i}', formatNumber(previewData.counts.install, locale))
                    .replace('{c}', formatNumber(previewData.counts.configure, locale))
                    .replace('{r}', formatNumber(previewData.counts.remove, locale))}
                </span>
              </div>

              {previewData.remove.length > 0 && (
                <div className="rounded-control border border-bad-line bg-bad-soft p-3 space-y-2">
                  <div className="font-semibold text-bad">
                    {translate(locale, 'xwhmMonitoring.repairCenter.repairRemovesPackages')}
                  </div>
                  <div className="font-mono text-[12px] text-text break-all">
                    <Bdi>{previewData.remove.join(', ')}</Bdi>
                  </div>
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
    </div>
  )
}
