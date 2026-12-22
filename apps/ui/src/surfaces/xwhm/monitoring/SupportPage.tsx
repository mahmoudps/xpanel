import { Download, Mail, RefreshCw, ShieldCheck } from 'lucide-react'
import { useCallback, useMemo, useState } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
import type { LocaleCode } from '../../../lib/types.ts'
import { Card, CardBody, CardHeader } from '../../../components/Card.tsx'
import { Columns } from '../../../components/Columns.tsx'
import { EmptyState } from '../../../components/EmptyState.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { LiveReadState } from '../../../components/LiveReadState.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { Skeleton } from '../../../components/Skeleton.tsx'
import { StatStrip, type StatItem } from '../../../components/StatStrip.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { ApiError, apiGet } from '../../../lib/api-client.ts'
import { useAuth } from '../../../lib/auth-context.tsx'
import { formatDateTime, formatDuration, formatNumber } from '../../../lib/formatters.ts'
import { expectedServices } from '../../../lib/host-services.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { stateLabel } from '../../../lib/state-labels.ts'
import { useWhmPageMeta } from './hooks.ts'
import type { SupportSummaryPayload, WorkspacePageProps } from './types.ts'
import './messages.ts'

// The bundle manifest names its parts by id; the server's English text is the fallback.
const MANIFEST_TEXT: Record<string, string> = {
  release: 'xwhmMonitoring.support.manifestText.release',
  services: 'xwhmMonitoring.support.manifestText.services',
  resources: 'xwhmMonitoring.support.manifestText.resources',
  generation: 'xwhmMonitoring.support.manifestText.generation',
  drift: 'xwhmMonitoring.support.manifestText.drift',
  failedJobs: 'xwhmMonitoring.support.manifestText.failedJobs',
  secrets: 'xwhmMonitoring.support.manifestText.secrets',
  accounts: 'xwhmMonitoring.support.manifestText.accounts',
  configuration: 'xwhmMonitoring.support.manifestText.configuration',
}

function manifestText(locale: LocaleCode, id: string, fallback: string): string {
  const key = MANIFEST_TEXT[id]
  return key ? translate(locale, key) : fallback
}

export default function SupportPage(props: WorkspacePageProps) {
  const { title, breadcrumbs, capabilityState } = useWhmPageMeta(props)
  const { locale, t } = useI18n()
  const { principal } = useAuth()
  const { pushToast } = useToast()
  const isRoot = principal?.kind === 'root'

  const [downloading, setDownloading] = useState(false)

  const supportResource = useLiveResource<SupportSummaryPayload | null>(
    async (signal) => {
      if (!isRoot) return null
      return apiGet<SupportSummaryPayload>('/api/server/support', { signal })
    },
    { deps: [isRoot], topics: ['state', 'job'] },
  )

  const data = supportResource.data

  const handleDownloadBundle = useCallback(async () => {
    if (!data?.manifest?.id || downloading) return
    setDownloading(true)
    try {
      const response = await fetch(`/api/server/support/bundle?manifest=${encodeURIComponent(data.manifest.id)}`, {
        method: 'GET',
        credentials: 'same-origin',
        cache: 'no-store',
      })
      if (!response.ok) {
        const errPayload = (await response.json().catch(() => null)) as { message?: string } | null
        throw new Error(errPayload?.message || `HTTP ${response.status}`)
      }
      const blob = await response.blob()
      const disposition = response.headers.get('content-disposition') ?? ''
      const filenameMatch = /filename="([^"]+)"/.exec(disposition)
      const filename = filenameMatch?.[1] ?? 'xpanel-support-bundle.json'
      const url = URL.createObjectURL(blob)
      const anchor = document.createElement('a')
      anchor.href = url
      anchor.download = filename
      document.body.appendChild(anchor)
      anchor.click()
      anchor.remove()
      URL.revokeObjectURL(url)
      pushToast({
        title: translate(locale, 'xwhmMonitoring.support.diagnosticsBundleDownloaded'),
        description: filename,
        tone: 'ok',
      })
    } catch (err) {
      pushToast({
        title: translate(locale, 'xwhmMonitoring.support.bundleDownloadFailed'),
        description: err instanceof Error ? err.message : t('states.errorDefaultBody'),
        tone: 'bad',
      })
    } finally {
      setDownloading(false)
    }
  }, [data?.manifest?.id, downloading, locale, pushToast, t])

  const summary = data?.summary ?? null

  const stats = useMemo<StatItem[]>(() => {
    const services = summary?.services.items ?? []
    const expected = expectedServices(services)
    const stopped = expected.filter((service) => service.state !== 'active')
    const unused = services.filter((service) => service.state === 'unused')
    const names = (rows: typeof services) => <Bdi>{rows.map((service) => service.label).join(', ')}</Bdi>
    const generation = summary?.generation
    const drift = summary?.drift
    const failed = summary?.failedJobs
    return [
      {
        id: 'release',
        label: translate(locale, 'xwhmMonitoring.support.panelRelease'),
        value: summary?.release ? <Bdi>{summary.release}</Bdi> : '—',
        helper: generation?.id !== undefined
          ? translate(locale, 'xwhmMonitoring.common.generationId').replace('{id}', String(generation.id))
          : undefined,
      },
      {
        id: 'os',
        label: translate(locale, 'xwhmMonitoring.support.operatingSystem'),
        value: summary ? <Bdi>{`${summary.os.id} ${summary.os.versionId}`}</Bdi> : '—',
        helper: summary?.os.prettyName ? <Bdi>{summary.os.prettyName}</Bdi> : undefined,
      },
      {
        id: 'uptime',
        label: translate(locale, 'xwhmMonitoring.support.hostUptime'),
        value: summary && summary.uptimeSeconds !== null ? formatDuration(summary.uptimeSeconds, locale) : '—',
      },
      {
        id: 'services',
        label: translate(locale, 'xwhmMonitoring.support.servicesRunning'),
        value: summary?.services.state === 'read'
          ? <Bdi>{`${formatNumber(expected.length - stopped.length, locale)} / ${formatNumber(expected.length, locale)}`}</Bdi>
          : '—',
        helper: stopped.length + unused.length > 0
          ? (
              <>
                {stopped.length > 0 && <div>{translate(locale, 'xwhmMonitoring.support.stopped')} {names(stopped)}</div>}
                {unused.length > 0 && <div>{names(unused)}: {stateLabel(locale, 'unused')}</div>}
              </>
            )
          : undefined,
        badge: stopped.length > 0 ? { tone: 'warn', label: translate(locale, 'xwhmMonitoring.support.attention') } : undefined,
      },
      {
        id: 'failed-jobs',
        label: translate(locale, 'xwhmMonitoring.support.recentFailedJobs'),
        value: failed?.state === 'read' ? formatNumber(failed.items.length, locale) : '—',
        helper: drift?.count !== undefined
          ? translate(locale, 'xwhmMonitoring.support.countDriftedFiles').replace('{count}', formatNumber(drift.count, locale))
          : undefined,
        badge: failed?.state === 'read'
          ? failed.items.length > 0
            ? { tone: 'warn', label: translate(locale, 'xwhmMonitoring.support.attention') }
            : { tone: 'ok', label: translate(locale, 'xwhmMonitoring.support.clear') }
          : undefined,
      },
    ]
  }, [locale, summary])

  return (
    <div className="space-y-6">
      <PageHeader
        title={title}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state={capabilityState} />}
        primaryAction={
          isRoot
            ? {
                label: downloading
                  ? translate(locale, 'xwhmMonitoring.support.preparingBundle')
                  : translate(locale, 'xwhmMonitoring.support.downloadBundle'),
                icon: <Download className="size-4" />,
                disabled: downloading || !summary,
                onClick: () => {
                  void handleDownloadBundle()
                },
              }
            : undefined
        }
        secondaryActions={
          isRoot
            ? [
                {
                  id: 'refresh',
                  label: t('common.refresh'),
                  icon: <RefreshCw className="size-4" />,
                  onSelect: supportResource.reload,
                },
              ]
            : []
        }
      />

      {!isRoot ? (
        <Card>
          <EmptyState
            title={translate(locale, 'xwhmMonitoring.common.rootAdministratorScopeRequired')}
            description={translate(locale, 'xwhmMonitoring.support.hostDiagnosticsBundlesGeneratedOnly')}
          />
        </Card>
      ) : (
        <>
          {supportResource.error && (
            <ErrorState
              message={supportResource.error.message}
              unknownOutcome={supportResource.error instanceof ApiError ? supportResource.error.unknownOutcome : false}
              onRetry={supportResource.reload}
            />
          )}

          {supportResource.loading && !data ? (
            <div className="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-4 gap-4" aria-busy="true">
              <Skeleton heightClass="h-28" />
              <Skeleton heightClass="h-28" />
              <Skeleton heightClass="h-28" />
              <Skeleton heightClass="h-28" />
            </div>
          ) : (
            <>
              <StatStrip items={stats} />

              <Columns split="4:8">
                <Card>
                  <CardHeader
                    title={translate(locale, 'xwhmMonitoring.support.supportContact')}
                    subtitle={translate(locale, 'xwhmMonitoring.support.configuredBrandingThemes')}
                  />
                  <CardBody>
                    {data?.contact.state === 'configured' ? (
                      <div className="space-y-3 text-[14px] leading-[22px]">
                        {data.contact.email && (
                          <div className="flex items-center gap-2">
                            <Mail className="size-4 text-muted shrink-0" aria-hidden="true" />
                            <a href={`mailto:${data.contact.email}`} className="text-accent hover:underline">
                              <Bdi>{data.contact.email}</Bdi>
                            </a>
                          </div>
                        )}
                        {data.contact.url && (
                          <div>
                            <a href={data.contact.url} target="_blank" rel="noreferrer noopener" className="text-accent hover:underline">
                              <Bdi>{data.contact.url}</Bdi>
                            </a>
                          </div>
                        )}
                      </div>
                    ) : (
                      <EmptyState
                        title={translate(locale, 'xwhmMonitoring.support.noSupportContactConfigured')}
                        description={translate(locale, 'xwhmMonitoring.support.addSupportEmailPortalUrl')}
                      />
                    )}
                  </CardBody>
                </Card>

                <Card>
                  <CardHeader
                    title={translate(locale, 'xwhmMonitoring.support.redactedBundleManifest')}
                    subtitle={data?.manifest.id ? (
                      <span className="font-mono">
                        <Bdi>{data.manifest.id}</Bdi>
                      </span>
                    ) : undefined}
                    actions={<StatusBadge tone="ok" icon={<ShieldCheck className="size-3.5 shrink-0" />} label={translate(locale, 'xwhmMonitoring.support.secretsExcluded')} />}
                  />
                  <CardBody className="grid gap-4 @min-[40rem]/page:grid-cols-[minmax(0,3fr)_minmax(0,2fr)]">
                    <div>
                      <h3 className="mb-2 text-[13px] leading-[20px] font-semibold text-text">
                        {translate(locale, 'xwhmMonitoring.support.includedSections')}
                      </h3>
                      <ul className="ps-4 space-y-1 text-[13px] leading-[20px] text-text-2">
                        {(data?.manifest.sections ?? []).map((sec) => (
                          <li key={sec.id}>
                            {manifestText(locale, sec.id, sec.text)}
                          </li>
                        ))}
                      </ul>
                    </div>

                    <div>
                      <h3 className="mb-2 text-[13px] leading-[20px] font-semibold text-text">
                        {translate(locale, 'xwhmMonitoring.support.excludedExport')}
                      </h3>
                      <ul className="ps-4 space-y-1 text-[13px] leading-[20px] text-muted">
                        {(data?.manifest.excluded ?? []).map((ex) => (
                          <li key={ex.id}>
                            {manifestText(locale, ex.id, ex.text)}
                          </li>
                        ))}
                      </ul>
                    </div>
                  </CardBody>
                </Card>
              </Columns>

              {summary && summary.failedJobs.items.length > 0 && (
                <Card>
                  <CardHeader
                    title={translate(locale, 'xwhmMonitoring.support.failedHostJobsIncludedSummary')}
                  />
                  <CardBody className="grid gap-2 @min-[50rem]/page:grid-cols-2 @min-[50rem]/page:[&>:last-child:nth-child(odd)]:col-span-2">
                    {summary.failedJobs.items.map((job) => (
                      <div
                        key={job.id}
                        className="min-w-0 rounded-control border border-bad-line bg-bad-soft p-3"
                      >
                        <div className="font-mono text-[13px] leading-[20px] font-semibold text-text">
                          <Bdi>{job.referenceCode ?? job.id}</Bdi> · <Bdi>{job.kind}</Bdi>
                        </div>
                        {job.error && <div className="text-[12px] leading-[18px] text-text-2 wrap-anywhere"><Bdi>{job.error}</Bdi></div>}
                        <div className="text-[12px] leading-[18px] text-muted tabular-nums" data-ds-ts="true">
                          <Bdi>{formatDateTime(job.failedAt, locale)}</Bdi>
                        </div>
                      </div>
                    ))}
                  </CardBody>
                </Card>
              )}
            </>
          )}
        </>
      )}
    </div>
  )
}
