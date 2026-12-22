import { Gauge, RefreshCw } from 'lucide-react'
import { useMemo } from 'react'
import { useNavigate } from 'react-router'
import { Bdi } from '../../../components/Bdi.tsx'
import { Card, CardBody, CardHeader } from '../../../components/Card.tsx'
import { DataTable, type DataTableColumn } from '../../../components/DataTable.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { Skeleton } from '../../../components/Skeleton.tsx'
import { StatStrip, type StatItem } from '../../../components/StatStrip.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { ApiError, apiGet } from '../../../lib/api-client.ts'
import { diskUsedPercent, formatBytes, formatDateTime, formatDuration, formatNumber, formatPercent } from '../../../lib/formatters.ts'
import { hostServiceTone, type HostServiceRow } from '../../../lib/host-services.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { BarMeter } from './BarMeter.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { useWhmPageMeta } from './hooks.ts'
import { diskSplit } from './i18n.ts'
import type { HostInfoPayload, WorkspacePageProps } from './types.ts'
import { stateLabel } from '../../../lib/state-labels.ts'
import { webStackName } from '../../../lib/web-stack.ts'
import './messages.ts'

interface ServicesPayload {
  readonly services?: readonly HostServiceRow[]
}

export default function ServerInformationPage(props: WorkspacePageProps) {
  const { title, breadcrumbs } = useWhmPageMeta(props)
  const { locale, t } = useI18n()
  const navigate = useNavigate()

  const infoResource = useLiveResource<HostInfoPayload>(
    (signal) => apiGet<HostInfoPayload>('/api/server/info', { signal }),
    { topics: ['state', 'job', 'host:metrics', 'host:services'] },
  )

  const servicesResource = useLiveResource<ServicesPayload>(
    (signal) => apiGet<ServicesPayload>('/api/server/services', { signal }),
    { topics: ['state', 'job', 'host:metrics', 'host:services'] },
  )

  const info = infoResource.data
  const id = info?.identity

  const stats = useMemo<StatItem[]>(() => {
    const memTotal = info?.memory?.totalBytes
    const memAvail = info?.memory?.availableBytes
    const memUsed = memTotal !== undefined && memAvail !== undefined ? Math.max(0, memTotal - memAvail) : undefined
    const memPct = memTotal && memTotal > 0 && memUsed !== undefined ? (memUsed / memTotal) * 100 : null

    return [
      {
        id: 'hostname',
        label: translate(locale, 'xwhmMonitoring.serverInformation.hostname'),
        value: id?.hostname ? <Bdi>{id.hostname}</Bdi> : '—',
        helper: id?.system ? <Bdi>{id.system}</Bdi> : undefined,
      },
      {
        id: 'uptime',
        label: translate(locale, 'xwhmMonitoring.serverInformation.kernelUptime'),
        value: id?.uptimeSeconds !== undefined ? formatDuration(id.uptimeSeconds, locale) : '—',
        helper: id?.kernel ? <Bdi>{id.kernel}</Bdi> : undefined,
      },
      {
        id: 'cpu',
        label: translate(locale, 'xwhmMonitoring.serverInformation.processors'),
        value: id?.cores !== undefined ? formatNumber(id.cores, locale) : '—',
        helper: id?.model ? <Bdi>{id.model}</Bdi> : undefined,
      },
      {
        id: 'memory',
        label: translate(locale, 'xwhmMonitoring.common.memory'),
        value: memTotal !== undefined ? formatBytes(memTotal, locale) : '—',
        helper: memPct !== null && memAvail !== undefined
          ? `${formatPercent(100 - memPct, locale, 1)} ${translate(locale, 'xwhmMonitoring.serverInformation.available')} (${formatBytes(memAvail, locale)})`
          : undefined,
      },
    ]
  }, [id, info?.memory, locale])

  const diskRows = useMemo(() => {
    if (info?.disks && info.disks.length > 0) return info.disks
    return info?.disk ? [info.disk] : []
  }, [info?.disk, info?.disks])

  const diskColumns = useMemo<DataTableColumn<NonNullable<HostInfoPayload['disks']>[number]>[]>(() => [
    {
      id: 'mount',
      header: translate(locale, 'xwhmMonitoring.serverInformation.mount'),
      cell: (row) => (
        <div>
          <div className="font-mono font-semibold text-text"><Bdi>{row.mount}</Bdi></div>
          <div className="text-[12px] text-muted font-mono"><Bdi>{row.filesystem}</Bdi></div>
        </div>
      ),
      sortValue: (row) => row.mount,
      mobileRole: 'primary',
    },
    {
      id: 'size',
      header: translate(locale, 'xwhmMonitoring.common.usedTotal'),
      numeric: true,
      cell: (row) => (
        <div className="tabular-nums text-[13px]">
          <div><Bdi>{`${formatBytes(row.usedBytes, locale)} / ${formatBytes(row.totalBytes, locale)}`}</Bdi></div>
          <div className="text-[12px] text-muted">{diskSplit(row, locale)}</div>
        </div>
      ),
      mobileRole: 'secondary',
    },
    {
      id: 'usage',
      header: translate(locale, 'xwhmMonitoring.common.usage'),
      numeric: true,
      cell: (row) => {
        const pct = diskUsedPercent(row)
        return (
          <div className="min-w-28 space-y-1">
            <div className="text-[12px] tabular-nums">{pct === null ? '—' : formatPercent(pct, locale, 1)}</div>
            <BarMeter value={pct} label={row.mount} warnAt={85} badAt={95} />
          </div>
        )
      },
      mobileRole: 'metric',
    },
  ], [locale])

  return (
    <div className="space-y-6">
      <PageHeader
        title={title}
        breadcrumbs={breadcrumbs}
        statusPill={
          info?.sampledAt ? (
            <span className="text-[12px] text-muted tabular-nums" data-ds-ts="true">
              <Bdi>{formatDateTime(info.sampledAt, locale)}</Bdi>
            </span>
          ) : undefined
        }
        primaryAction={{
          label: translate(locale, 'xwhmMonitoring.common.runBenchmark'),
          icon: <Gauge className="size-4" />,
          onClick: () => navigate('/whm/monitoring/benchmark'),
        }}
        secondaryActions={[
          {
            id: 'refresh',
            label: t('common.refresh'),
            icon: <RefreshCw className="size-4" />,
            onSelect: () => {
              infoResource.reload()
              servicesResource.reload()
            },
          },
        ]}
      />

      {infoResource.error && (
        <ErrorState
          message={infoResource.error.message}
          unknownOutcome={infoResource.error instanceof ApiError ? infoResource.error.unknownOutcome : false}
          onRetry={infoResource.reload}
        />
      )}

      {infoResource.loading && !info ? (
        <div className="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-4 gap-4" aria-busy="true">
          <Skeleton heightClass="h-28" />
          <Skeleton heightClass="h-28" />
          <Skeleton heightClass="h-28" />
          <Skeleton heightClass="h-28" />
        </div>
      ) : (
        <>
          <StatStrip items={stats} />

          <div className="grid grid-cols-1 lg:grid-cols-2 gap-6">
            <Card>
              <CardHeader title={translate(locale, 'xwhmMonitoring.serverInformation.platformKernelIsolation')} />
              <CardBody className="space-y-3 text-[14px] leading-[22px]">
                <div className="flex items-center justify-between gap-2">
                  <span className="text-text-2">{translate(locale, 'xwhmMonitoring.serverInformation.panelVersion')}</span>
                  <span className="font-mono text-text">{id?.version ? <Bdi>{id.version}</Bdi> : '—'}</span>
                </div>
                <div className="flex items-center justify-between gap-2">
                  <span className="text-text-2">{translate(locale, 'xwhmMonitoring.serverInformation.webEngine')}</span>
                  <span className="text-text">{id?.engine ? <Bdi>{webStackName(id.engine)}</Bdi> : '—'}</span>
                </div>
                <div className="flex items-center justify-between gap-2">
                  <span className="text-text-2">{translate(locale, 'xwhmMonitoring.serverInformation.panelDomain')}</span>
                  <span className="font-mono text-text">{id?.panelDomain ? <Bdi>{id.panelDomain}</Bdi> : '—'}</span>
                </div>
                {id?.enforcedLimits && (
                  <div className="pt-2 border-t border-line flex flex-wrap items-center gap-2">
                    <span className="text-[13px] text-text-2 me-2">{translate(locale, 'xwhmMonitoring.serverInformation.cgroupV2Controllers')}:</span>
                    {(['cpu', 'memory', 'io', 'pids'] as const).map((ctrl) => (
                      <StatusBadge
                        key={ctrl}
                        tone={id.enforcedLimits![ctrl] ? 'ok' : 'neutral'}
                        label={ctrl}
                      />
                    ))}
                  </div>
                )}
                {id?.observedLimits && (
                  <div className="pt-2 border-t border-line flex items-center justify-between gap-2">
                    <span className="text-[13px] text-text-2">{translate(locale, 'xwhmMonitoring.serverInformation.accountLimitVerification')}</span>
                    <StatusBadge
                      tone={id.observedLimits.status === 'verified' ? 'ok' : id.observedLimits.status === 'gaps' ? 'warn' : 'neutral'}
                      label={stateLabel(locale, id.observedLimits.status)}
                    />
                  </div>
                )}
              </CardBody>
            </Card>

            <Card>
              <CardHeader title={translate(locale, 'xwhmMonitoring.serverInformation.tlsCertificatesServices')} />
              <CardBody className="space-y-4">
                {(info?.certificates ?? []).length > 0 && (
                  <div className="space-y-2">
                    <h3 className="text-[13px] font-semibold text-text">
                      {translate(locale, 'xwhmMonitoring.serverInformation.listenerCertificates')}
                    </h3>
                    {(info?.certificates ?? []).map((cert, idx) => (
                      <div key={idx} className="rounded-control border border-line bg-subtle p-3 flex flex-wrap items-center justify-between gap-2">
                        <span className="font-mono text-[12px] text-text"><Bdi>{cert.names.join(', ')}</Bdi></span>
                        <span className="text-[12px] text-muted tabular-nums" data-ds-ts="true">
                          <Bdi>{formatDateTime(cert.notAfter, locale)}</Bdi>
                        </span>
                      </div>
                    ))}
                  </div>
                )}

                {(servicesResource.data?.services ?? []).length > 0 && (
                  <div className="flex flex-wrap gap-2">
                    {(servicesResource.data?.services ?? []).map((svc) => (
                      <StatusBadge
                        key={svc.id}
                        tone={hostServiceTone(svc.state)}
                        label={`${svc.label}: ${stateLabel(locale, svc.state)}`}
                      />
                    ))}
                  </div>
                )}
              </CardBody>
            </Card>
          </div>

          <DataTable
            rows={diskRows}
            columns={diskColumns}
            getRowId={(r) => r.mount}
            getRowLabel={(r) => `${r.mount} ${r.filesystem}`}
            searchable={false}
            pageSize={25}
          />
        </>
      )}
    </div>
  )
}
