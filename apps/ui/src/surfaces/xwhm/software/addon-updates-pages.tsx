import { Play, RefreshCw, RotateCw, ShieldCheck, Square } from 'lucide-react'
import { useMemo, useState } from 'react'
import { Link } from 'react-router'
import { IsolatedText } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Card, CardBody, CardHeader } from '../../../components/Card.tsx'
import { Columns } from '../../../components/Columns.tsx'
import { CodeBlock } from '../../../components/index.ts'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { DataTable, type DataTableBulkAction, type DataTableColumn, type RowAction } from '../../../components/DataTable.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Field } from '../../../components/Field.tsx'
import { Input } from '../../../components/Input.tsx'
import { LiveFormNotice } from '../../../components/LiveFormNotice.tsx'
import { LiveReadState } from '../../../components/LiveReadState.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { Select } from '../../../components/Select.tsx'
import { TableSkeleton } from '../../../components/Skeleton.tsx'
import { StatStrip, type StatItem } from '../../../components/StatStrip.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { Switch } from '../../../components/Switch.tsx'
import { Tabs } from '../../../components/Tabs.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { apiGet, apiPost } from '../../../lib/api-client.ts'
import { formatNumber } from '../../../lib/formatters.ts'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import { stateLabel } from '../../../lib/state-labels.ts'
import type { CapabilityState } from '../../../lib/types.ts'
import {
  ApiErrorBanner,
  JobReceiptBanner,
  parseActionFailure,
  parseApiFailure,
  ServiceStateBadge,
  stateTone,
  Tech,
  TimestampCell,
  useWhmPageMeta,
  type ParsedApiFailure,
  type WorkspacePageProps,
} from './shared.tsx'
import { translate } from '../../../lib/i18n.tsx'
import { SecurityUpdates } from './SecurityUpdates.tsx'
import './messages.ts'

type AddonServiceId = 'memcached' | 'rabbitmq' | 'elasticsearch' | 'opensearch'

interface AddonServiceRow {
  readonly id: AddonServiceId
  readonly unit: string
  readonly componentId: string | null
  readonly state: 'read' | 'unavailable'
  readonly load: string | null
  readonly active: string | null
  readonly sub: string | null
  readonly boot: string | null
  readonly revision: string | null
}

interface AddonServicesView {
  readonly state: 'read' | 'unavailable'
  readonly observedAt: string
  readonly services: readonly AddonServiceRow[]
  readonly actions: { readonly control: boolean }
}

interface AddonConfigItem {
  readonly serviceId: AddonServiceId
  readonly name: string
  readonly unit: string
  /** null when the server's files do not set the value. */
  readonly memoryLimitMb: number | null
  readonly bindAddress: '127.0.0.1' | '::1' | '0.0.0.0' | null
  readonly maxConnections: number | null
  readonly dropInPath: string
  readonly previewText: string
}

type AddonBind = '127.0.0.1' | '::1' | '0.0.0.0' | ''

interface AddonCfgFields {
  readonly mem: string
  readonly bind: AddonBind
  readonly maxConn: string
}

interface AddonConfigPayload {
  readonly revision: string
  readonly services: readonly AddonConfigItem[]
}

export function AddonServicesPage(props: WorkspacePageProps) {
  const { locale, t, pageTitle, breadcrumbs } = useWhmPageMeta(props)
  const { pushToast } = useToast()

  const [busy, setBusy] = useState(false)
  const [actionError, setError] = useState<ParsedApiFailure | null>(null)
  const [jobReceipt, setJobReceipt] = useState<{ id: string } | null>(null)

  const [cfgService, setCfgService] = useState<AddonServiceId>('memcached')
  const [previewText, setCfgPreview] = useState<string | null>(null)

  const [confirmAction, setConfirmAction] = useState<{
    readonly title: string
    readonly description: string
    readonly targetLabel: string
    readonly reversible: boolean
    readonly destructive?: boolean
    readonly onConfirm: () => Promise<void>
  } | null>(null)

  const { data, loading, error: loadError, reload } = useLiveResource(
    async (signal) => {
      const [svcRes, cfgRes] = await Promise.all([
        apiGet<AddonServicesView>('/api/server/software/addon-services', { signal }),
        apiGet<AddonConfigPayload>('/api/server/software/addon-services/config', { signal }).then(
          value => ({ value, failure: null }),
          (failure: unknown) => ({ value: null, failure }),
        ),
      ])
      return { view: svcRes, configData: cfgRes.value, configFailure: cfgRes.failure }
    },
    { topics: ['state', 'job', 'host:services'] },
  )
  const view = data?.view ?? null
  const configData = data?.configData ?? null
  const configError = data?.configFailure ? parseApiFailure(data.configFailure, locale) : null
  const error = actionError ?? (loadError ? parseApiFailure(loadError, locale) : null)
  const load = async () => {
    setError(null)
    await reload()
  }

  // One entry per service, so switching the selected service never mixes values.
  const savedCfg = useMemo(
    () =>
      configData
        ? {
            fields: Object.fromEntries(
              configData.services.map(item => [
                item.serviceId,
                {
                  mem: item.memoryLimitMb === null ? '' : String(item.memoryLimitMb),
                  bind: (item.bindAddress ?? '') as AddonBind,
                  maxConn: item.maxConnections === null ? '' : String(item.maxConnections),
                },
              ]),
            ) as Partial<Record<AddonServiceId, AddonCfgFields>>,
            revision: configData.revision,
          }
        : null,
    [configData],
  )
  const cfgForm = useLiveForm(savedCfg, { fields: {}, revision: '' })
  const cfgItem = configData?.services.find(item => item.serviceId === cfgService) ?? null
  const cfgFields = cfgForm.values.fields[cfgService] ?? { mem: '', bind: '' as AddonBind, maxConn: '' }
  const { mem: cfgMem, bind: cfgBind, maxConn: cfgMaxConn } = cfgFields
  const setCfgField = (patch: Partial<AddonCfgFields>) =>
    cfgForm.setValues(current => ({
      ...current,
      fields: { ...current.fields, [cfgService]: { ...cfgFields, ...current.fields[cfgService], ...patch } },
    }))
  const setCfgMem = (value: string) => setCfgField({ mem: value })
  const setCfgBind = (value: AddonBind) => setCfgField({ bind: value })
  const setCfgMaxConn = (value: string) => setCfgField({ maxConn: value })
  const cfgUnset = {
    memory: cfgItem?.memoryLimitMb === null,
    bind: cfgItem?.bindAddress === null,
    maxConn: cfgItem?.maxConnections === null,
  }
  const cfgPreview = previewText ?? cfgItem?.previewText ?? ''

  const sendServiceAction = (row: AddonServiceRow, action: 'start' | 'stop' | 'restart') => {
    if (!row.revision) return
    const run = async () => {
      const res = await apiPost<{ job: { id: string } }>('/api/server/software/addon-services/action', {
        serviceId: row.id,
        action,
        expectedRevision: row.revision,
      })
      setJobReceipt(res.job)
      pushToast({
        title: translate(locale, 'xwhmSoftware.addonUpdates.submittedActionUnit', {
          action,
          unit: row.unit,
        }),
        tone: 'ok',
      })
      await load()
    }

    if (action === 'stop' || action === 'restart') {
      setConfirmAction({
        title: translate(locale, 'xwhmSoftware.addonUpdates.actionUnit', { action, unit: row.unit }),
        description: translate(locale, 'xwhmSoftware.addonUpdates.clientsServiceLoseTheirConnection'),
        targetLabel: row.unit,
        reversible: action === 'stop',
        destructive: action === 'stop',
        onConfirm: run,
      })
      return
    }
    setBusy(true)
    setError(null)
    void run()
      .catch(err => setError(parseActionFailure(err, locale)))
      .finally(() => setBusy(false))
  }

  const columns = useMemo<DataTableColumn<AddonServiceRow>[]>(() => [
    {
      id: 'id',
      header: translate(locale, 'xwhmSoftware.common.service'),
      cell: r => (
        <div className="space-y-0.5">
          <div className="font-medium text-text capitalize">{r.id}</div>
          <div className="text-[12px] text-muted"><Tech>{r.unit}</Tech></div>
        </div>
      ),
      sortValue: r => r.id,
      mobileRole: 'primary',
    },
    {
      id: 'load',
      header: translate(locale, 'xwhmSoftware.addonUpdates.unitState'),
      cell: r => (r.load ? stateLabel(locale, r.load) : <span className="text-muted">—</span>),
      mobileRole: 'secondary',
    },
    {
      id: 'active',
      header: translate(locale, 'xwhmSoftware.addonUpdates.runtime'),
      cell: r => (
        <ServiceStateBadge
          state={r.load === 'not-found' ? 'not-installed' : (r.active ?? r.state)}
          locale={locale}
        />
      ),
      mobileRole: 'metric',
    },
    {
      id: 'boot',
      header: translate(locale, 'xwhmSoftware.addonUpdates.bootState'),
      cell: r => (r.boot ? <Tech>{r.boot}</Tech> : <span className="text-muted">—</span>),
    },
  ], [locale])

  const canControl = (row: AddonServiceRow) =>
    Boolean(view?.actions.control) && row.load !== null && row.load !== 'not-found' && Boolean(row.revision)

  const rowActions: readonly RowAction<AddonServiceRow>[] = [
    {
      id: 'start',
      action: r => (
        <Button size="sm" variant="secondary" leadingIcon={<Play className="size-3.5" />} disabled={busy || !canControl(r)} onClick={() => sendServiceAction(r, 'start')}>
          {translate(locale, 'xwhmSoftware.common.start')}
        </Button>
      ),
    },
    {
      id: 'restart',
      action: r => (
        <Button size="sm" variant="secondary" leadingIcon={<RotateCw className="size-3.5" />} disabled={busy || !canControl(r)} onClick={() => sendServiceAction(r, 'restart')}>
          {translate(locale, 'xwhmSoftware.common.restart')}
        </Button>
      ),
    },
    {
      id: 'stop',
      action: r => (
        <Button size="sm" variant="danger" leadingIcon={<Square className="size-3.5" />} disabled={busy || !canControl(r)} onClick={() => sendServiceAction(r, 'stop')}>
          {translate(locale, 'xwhmSoftware.common.stop')}
        </Button>
      ),
    },
  ]

  const submitDropIn = async (mode: 'preview' | 'apply') => {
    if (!configData) return
    setBusy(true)
    setError(null)
    try {
      const body: Record<string, unknown> = {
        mode,
        serviceId: cfgService,
        memoryLimitMb: Number(cfgMem),
        bindAddress: cfgBind,
        maxConnections: cfgService === 'memcached' && cfgMaxConn.trim() ? Number(cfgMaxConn) : null,
      }
      if (mode === 'apply') body.expectedRevision = cfgForm.values.revision
      const res = await apiPost<{ previewText?: string }>('/api/server/software/addon-services/config', body)
      if (typeof res.previewText === 'string') setCfgPreview(res.previewText)
      if (mode === 'apply') {
        cfgForm.markSaved()
        setCfgPreview(null)
        pushToast({ title: translate(locale, 'xwhmSoftware.addonUpdates.addonDropinApplied'), tone: 'ok' })
        await load()
      }
    } catch (err) {
      setError(parseActionFailure(err, locale, translate(locale, mode === 'preview' ? 'xwhmSoftware.common.previewDropin' : 'xwhmSoftware.addonUpdates.applyDropin')))
    } finally {
      setBusy(false)
    }
  }

  return (
    <div className="space-y-4">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={view && <LiveReadState state={view.state === 'read' ? 'verified' : 'host-gated'} />}
        primaryAction={{
          label: translate(locale, 'common.refresh'),
          icon: <RefreshCw className="size-4" />,
          disabled: loading || busy,
          onClick: () => void load(),
        }}
        secondaryActions={[
          {
            id: 'catalog',
            label: translate(locale, 'xwhmSoftware.common.softwareCenter'),
            onSelect: () => {
              window.location.assign('/whm/software/catalog')
            },
          },
        ]}
      />

      <ApiErrorBanner error={error} onRetry={() => void load()} locale={locale} />
      {jobReceipt && <JobReceiptBanner jobId={jobReceipt.id} locale={locale} />}

      {loading && !view ? (
        <TableSkeleton rows={4} columns={5} />
      ) : (
        <Tabs
          items={[
            {
              value: 'services',
              label: translate(locale, 'xwhmSoftware.addonUpdates.serviceUnits'),
              content: (
                <DataTable
                  rows={view?.services ?? []}
                  columns={columns}
                  rowActions={rowActions}
                  getRowId={r => r.id}
                  getRowLabel={r => r.unit}
                  searchable={false}
                />
              ),
            },
            {
              value: 'config',
              label: translate(locale, 'xwhmSoftware.addonUpdates.resourceLimitsBind'),
              content: (
                <Columns>
                  <Card>
                    <CardHeader title={translate(locale, 'xwhmSoftware.addonUpdates.systemdDropinConfiguration')} />
                    <CardBody className="space-y-4">
                      {configError && (
                        <ErrorState
                          tone="warn"
                          title={t('states.partialDataTitle')}
                          message={configError.message}
                          unknownOutcome={configError.unknownOutcome}
                          onRetry={() => void load()}
                        />
                      )}
                      <LiveFormNotice form={cfgForm} />
                      <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
                        <Field label={translate(locale, 'xwhmSoftware.common.service')}>
                          {({ id }) => (
                            <Select
                              id={id}
                              value={cfgService}
                              onValueChange={val => {
                                cfgForm.discard()
                                setCfgPreview(null)
                                setCfgService(val as AddonServiceId)
                              }}
                              options={[
                                { value: 'memcached', label: 'Memcached' },
                                { value: 'rabbitmq', label: 'RabbitMQ' },
                                { value: 'elasticsearch', label: 'Elasticsearch' },
                                { value: 'opensearch', label: 'OpenSearch' },
                              ]}
                            />
                          )}
                        </Field>
                        <Field label={translate(locale, 'xwhmSoftware.addonUpdates.memoryLimitMib')} hint={cfgUnset.memory ? t('states.notSetOnServer') : undefined}>
                          {({ id }) => <Input id={id} type="number" technicalLtr value={cfgMem} onChange={e => setCfgMem(e.target.value)} disabled={busy} />}
                        </Field>
                        <Field label={translate(locale, 'xwhmSoftware.common.bindAddress')} hint={cfgUnset.bind ? t('states.notSetOnServer') : undefined}>
                          {({ id }) => (
                            <Select
                              id={id}
                              value={cfgBind}
                              placeholder={t('states.notSetOnServer')}
                              onValueChange={val => setCfgBind(val as '127.0.0.1' | '::1' | '0.0.0.0' | '')}
                              options={[
                                { value: '127.0.0.1', label: '127.0.0.1' },
                                { value: '::1', label: '::1' },
                                { value: '0.0.0.0', label: '0.0.0.0' },
                              ]}
                            />
                          )}
                        </Field>
                        {cfgService === 'memcached' && (
                          <Field label={translate(locale, 'xwhmSoftware.addonUpdates.maxConnections')} hint={cfgUnset.maxConn ? t('states.notSetOnServer') : undefined}>
                            {({ id }) => <Input id={id} type="number" technicalLtr value={cfgMaxConn} onChange={e => setCfgMaxConn(e.target.value)} disabled={busy} />}
                          </Field>
                        )}
                      </div>
                      <div className="flex flex-wrap gap-2">
                        <Button size="sm" variant="secondary" disabled={busy || !configData} onClick={() => void submitDropIn('preview')}>
                          {translate(locale, 'xwhmSoftware.common.previewDropin')}
                        </Button>
                        <Button size="sm" variant="primary" disabled={busy || !configData} onClick={() => void submitDropIn('apply')}>
                          {translate(locale, 'xwhmSoftware.addonUpdates.applyDropin')}
                        </Button>
                      </div>
                    </CardBody>
                  </Card>

                  <CodeBlock
                    title={translate(locale, 'xwhmSoftware.common.dropinPreview')}
                    language="systemd"
                    code={cfgPreview}
                    copyable={previewText !== null}
                  />
                </Columns>
              ),
            },
          ]}
        />
      )}

      <ConfirmDialog
        open={confirmAction !== null}
        onOpenChange={open => {
          if (!open) setConfirmAction(null)
        }}
        title={confirmAction?.title ?? ''}
        description={confirmAction?.description ?? ''}
        targetLabel={confirmAction?.targetLabel ?? ''}
        reversible={confirmAction?.reversible ?? false}
        destructive={confirmAction?.destructive}
        onConfirm={async () => {
          if (!confirmAction) return
          setBusy(true)
          setError(null)
          try {
            await confirmAction.onConfirm()
          } catch (err) {
            setError(parseActionFailure(err, locale, confirmAction.title))
          } finally {
            setBusy(false)
          }
        }}
      />
    </div>
  )
}

interface UpdatePackageRow {
  readonly name: string
  readonly current: string | null
  readonly candidate: string
  readonly origin: string
  readonly security: boolean
  readonly kernel: boolean
  /** Null when the package manager did not tell its holds. */
  readonly held: boolean | null
  readonly newInstall: boolean
}

interface UpdatePlanPayload {
  readonly plan: {
    readonly state: 'read' | 'unavailable'
    readonly source: 'apt' | 'dnf' | null
    readonly observedAt: string
    readonly revision: string | null
    readonly packages: readonly UpdatePackageRow[]
    readonly holds: readonly string[] | null
    readonly excludeKernel?: boolean
    readonly rebootRequired: boolean | 'not-read'
    readonly counts: { readonly total: number; readonly security: number; readonly kernel: number; readonly held: number | null }
    readonly reason?: string
  }
  readonly safety: {
    readonly state: 'read' | 'unavailable'
    readonly writers: readonly { readonly pid: number; readonly command: string }[]
    readonly database: 'clean' | 'interrupted' | 'damaged' | 'not-read'
  }
  readonly actions: { readonly refresh: boolean; readonly apply: boolean }
}

export function SystemUpdatesPage(props: WorkspacePageProps) {
  const { locale, t, pageTitle, breadcrumbs } = useWhmPageMeta(props)
  const { pushToast } = useToast()

  const [busy, setBusy] = useState(false)
  const [actionError, setError] = useState<ParsedApiFailure | null>(null)
  const [excludeKernel, setExcludeKernel] = useState(false)
  const [jobReceipt, setJobReceipt] = useState<{ id: string } | null>(null)
  const [confirmApply, setConfirmApply] = useState<{
    readonly mode: 'security' | 'all' | 'selected'
    readonly packages?: readonly string[]
  } | null>(null)

  const { data, loading, stale, error: loadError, reload } = useLiveResource(
    (signal) => {
      const suffix = excludeKernel ? '?excludeKernel=true' : ''
      return apiGet<UpdatePlanPayload>(`/api/server/updates/plan${suffix}`, { signal })
    },
    { deps: [excludeKernel] },
  )
  const error = actionError ?? (loadError ? parseApiFailure(loadError, locale) : null)
  const load = async () => {
    setError(null)
    await reload()
  }

  const capState: CapabilityState = !data || stale || loadError ? 'unavailable'
    : data.plan.state === 'unavailable' ? 'host-gated'
    : data.safety.state === 'read' ? 'verified' : 'unavailable'

  const stats = useMemo<StatItem[]>(() => {
    // A plan that could not be read still carries zeros.
    const counts = data?.plan.state === 'read' ? data.plan.counts : undefined
    return [
      {
        id: 'total',
        label: translate(locale, 'xwhmSoftware.addonUpdates.pendingUpdates'),
        value: counts ? formatNumber(counts.total, locale) : '—',
        helper: data?.plan.source ? <Tech>{data.plan.source}</Tech> : undefined,
      },
      {
        id: 'security',
        label: translate(locale, 'xwhmSoftware.addonUpdates.securityUpdates'),
        value: counts ? formatNumber(counts.security, locale) : '—',
        badge: counts
          ? {
              tone: counts.security > 0 ? 'warn' : 'ok',
              label: counts.security > 0 ? translate(locale, 'xwhmSoftware.addonUpdates.actionRecommended') : translate(locale, 'xwhmSoftware.addonUpdates.clean'),
            }
          : undefined,
      },
      {
        id: 'kernel',
        label: translate(locale, 'xwhmSoftware.addonUpdates.kernelHeld'),
        value: counts ? `${formatNumber(counts.kernel, locale)} / ${counts.held === null ? '—' : formatNumber(counts.held, locale)}` : '—',
        helper:
          data?.plan.rebootRequired === true
            ? translate(locale, 'xwhmSoftware.addonUpdates.rebootRequired')
            : data?.plan.rebootRequired === false
              ? translate(locale, 'xwhmSoftware.addonUpdates.noRebootRequired')
              : undefined,
      },
      {
        id: 'db',
        label: translate(locale, 'xwhmSoftware.addonUpdates.packageDatabase'),
        value: <StatusBadge tone={stateTone(data?.safety.database)} label={data?.safety.database ? stateLabel(locale, data.safety.database) : '—'} />,
        helper: data?.plan.observedAt ? <TimestampCell value={data.plan.observedAt} locale={locale} /> : undefined,
      },
    ]
  }, [data, locale])

  const columns = useMemo<DataTableColumn<UpdatePackageRow>[]>(() => [
    {
      id: 'name',
      header: translate(locale, 'xwhmSoftware.common.package'),
      cell: r => <Tech>{r.name}</Tech>,
      sortValue: r => r.name,
      mobileRole: 'primary',
    },
    {
      id: 'current',
      header: translate(locale, 'xwhmSoftware.common.installed'),
      cell: r => (r.current ? <Tech>{r.current}</Tech> : <span className="text-muted">{translate(locale, 'xwhmSoftware.addonUpdates.new')}</span>),
      mobileRole: 'secondary',
    },
    {
      id: 'candidate',
      header: translate(locale, 'xwhmSoftware.addonUpdates.candidate'),
      cell: r => <Tech>{r.candidate}</Tech>,
      mobileRole: 'metric',
    },
    {
      id: 'origin',
      header: translate(locale, 'xwhmSoftware.common.origin'),
      cell: r => (r.origin ? stateLabel(locale, r.origin) : '—'),
    },
    {
      id: 'kind',
      header: translate(locale, 'xwhmSoftware.addonUpdates.classification'),
      cell: r => (
        <div className="flex flex-wrap gap-1.5">
          {r.security && <StatusBadge tone="warn" label={translate(locale, 'xwhmSoftware.common.security')} />}
          {r.kernel && <StatusBadge tone="info" label={translate(locale, 'xwhmSoftware.addonUpdates.kernel')} />}
          {r.held && <StatusBadge tone="neutral" label={translate(locale, 'xwhmSoftware.addonUpdates.held')} />}
          {!r.security && !r.kernel && !r.held && (
            <span className="text-[13px] text-text-2">{r.held === null ? '—' : translate(locale, 'xwhmSoftware.common.regular')}</span>
          )}
        </div>
      ),
    },
  ], [locale])

  const bulkActions = useMemo<DataTableBulkAction<UpdatePackageRow>[]>(() => [
    {
      id: 'apply-selected',
      label: translate(locale, 'xwhmSoftware.addonUpdates.applySelectedUpdates'),
      onAction: rows => {
        const selectable = rows
          .filter(r => !r.held && !r.newInstall && !(excludeKernel && r.kernel))
          .map(r => r.name)
        if (selectable.length === 0) {
          pushToast({
            title: translate(locale, 'xwhmSoftware.addonUpdates.noEligiblePackagesSelected'),
            tone: 'warn',
          })
          return
        }
        setConfirmApply({ mode: 'selected', packages: selectable })
      },
    },
  ], [excludeKernel, locale, pushToast])

  const refreshLists = async () => {
    setBusy(true)
    setError(null)
    try {
      const res = await apiPost<{ job: { id: string } }>('/api/server/updates/refresh', {})
      setJobReceipt(res.job)
      pushToast({ title: translate(locale, 'xwhmSoftware.addonUpdates.repositoryListRefreshSubmitted'), tone: 'ok' })
    } catch (err) {
      setError(parseActionFailure(err, locale, translate(locale, 'xwhmSoftware.addonUpdates.refreshPackageLists')))
    } finally {
      setBusy(false)
    }
  }

  const executeUpdateJob = async () => {
    if (!confirmApply) return
    setBusy(true)
    setError(null)
    try {
      if (data?.plan.revision) {
        const res = await apiPost<{ job: { id: string } }>('/api/server/updates/apply', {
          expectedRevision: data.plan.revision,
          mode: confirmApply.mode,
          ...(confirmApply.packages ? { packages: confirmApply.packages } : {}),
          ...(excludeKernel ? { excludeKernel: true } : {}),
        })
        setJobReceipt(res.job)
        pushToast({ title: translate(locale, 'xwhmSoftware.addonUpdates.systemUpdateJobSubmitted'), tone: 'ok' })
      }
    } catch (err) {
      setError(parseActionFailure(err, locale, translate(locale, 'xwhmSoftware.addonUpdates.applyUpdates')))
    } finally {
      setBusy(false)
    }
  }

  const safety = !loading && !stale ? data?.safety : undefined
  const cmds = safety?.writers.map(w => `${w.command}:${w.pid}`).join(', ')
  const needsRepair = safety?.database === 'interrupted' || safety?.database === 'damaged'
  const warning = cmds ? (
    <IsolatedText
      tokens={[cmds]}
      text={translate(locale, 'xwhmSoftware.addonUpdates.anotherPackageManagerActiveCmds', { cmds })}
    />
  ) : needsRepair ? translate(locale, 'xwhmSoftware.addonUpdates.packageDatabaseRequiresRepairBefore')
    : safety && (safety.state !== 'read' || safety.database === 'not-read')
      ? <>{translate(locale, 'xwhmSoftware.addonUpdates.packageDatabase')} · {t('common.unavailable')}</>
      : null
  const canApply = !loading && !busy && !stale && !!data?.actions.apply

  return (
    <div className="space-y-4">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={!loading && <LiveReadState state={capState} />}
        subtitle={warning && (
          <span role="status" className="flex flex-wrap items-baseline gap-x-3 gap-y-1 font-medium text-warn">
            <span className="min-w-0 wrap-anywhere">{warning}</span>
            {needsRepair && (
              <Link to="/whm/monitoring/repair" className="text-accent underline underline-offset-2">
                {translate(locale, 'xwhmSoftware.addonUpdates.openRepairCenter')}
              </Link>
            )}
          </span>
        )}
        primaryAction={{
          label: translate(locale, 'xwhmSoftware.addonUpdates.updateSecurity'),
          icon: <ShieldCheck className="size-4" />,
          disabled: !canApply || (data?.plan.counts.security ?? 0) === 0,
          onClick: () => setConfirmApply({ mode: 'security' }),
        }}
        secondaryActions={[
          {
            id: 'apply-all',
            label: translate(locale, 'xwhmSoftware.addonUpdates.applyAllUpdates'),
            disabled: !canApply || (data?.plan.counts.total ?? 0) === 0,
            onSelect: () => setConfirmApply({ mode: 'all' }),
          },
          {
            id: 'refresh-lists',
            label: translate(locale, 'xwhmSoftware.addonUpdates.refreshPackageLists'),
            disabled: loading || busy || stale || !data?.actions.refresh,
            onSelect: () => void refreshLists(),
          },
          {
            id: 'reload',
            label: translate(locale, 'xwhmSoftware.addonUpdates.reloadPlan'),
            icon: <RefreshCw className="size-4" />,
            onSelect: () => void load(),
          },
        ]}
      />

      <ApiErrorBanner error={error} onRetry={load} locale={locale} />
      {jobReceipt && <JobReceiptBanner jobId={jobReceipt.id} locale={locale} />}

      {loading ? (
        <TableSkeleton rows={6} columns={5} />
      ) : stale ? (
        <ErrorState message={t('states.stale')} onRetry={load} />
      ) : !data ? null : data.plan.state === 'unavailable' ? (
        <ErrorState hostGated message={t('states.errorDefaultTitle')} />
      ) : (
        <div className="space-y-6">
          <DataTable
            rows={data.plan.packages}
            columns={columns}
            getRowId={r => r.name}
            getRowLabel={r => r.name}
            selectable={canApply}
            bulkActions={bulkActions}
            searchMatcher={(r, q) =>
              r.name.toLowerCase().includes(q) || r.origin.toLowerCase().includes(q)
            }
            emptyTitle={translate(locale, 'xwhmSoftware.addonUpdates.noPendingUpdates')}
            emptyDescription={translate(locale, 'xwhmSoftware.addonUpdates.allMonitoredPackagesMatchConfigured')}
            toolbarExtra={
              <Switch
                checked={excludeKernel}
                onCheckedChange={checked => {
                  setError(null)
                  setExcludeKernel(checked)
                }}
                disabled={busy}
                label={translate(locale, 'xwhmSoftware.addonUpdates.excludeKernelPackages')}
              />
            }
          />
          <StatStrip items={stats} />
        </div>
      )}

      <SecurityUpdates />

      <ConfirmDialog
        reversible={false}
        open={confirmApply !== null}
        onOpenChange={open => {
          if (!open) setConfirmApply(null)
        }}
        title={translate(locale, 'xwhmSoftware.addonUpdates.applySystemUpdates')}
        description={translate(locale, 'xwhmSoftware.addonUpdates.packagesUpgradedPackageMayRestart')}
        targetLabel={
          confirmApply?.mode === 'security'
            ? translate(locale, 'xwhmSoftware.addonUpdates.securityUpdates')
            : confirmApply?.mode === 'all'
              ? translate(locale, 'xwhmSoftware.addonUpdates.allUpdates')
              : confirmApply?.packages?.join(', ') ?? ''
        }
        confirmLabel={translate(locale, 'xwhmSoftware.addonUpdates.applyUpdates')}
        onConfirm={executeUpdateJob}
      />
    </div>
  )
}
