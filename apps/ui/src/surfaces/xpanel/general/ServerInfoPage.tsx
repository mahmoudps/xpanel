import { RefreshCw } from 'lucide-react'
import { useMemo, useState } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
import { Card, CardBody, CardHeader } from '../../../components/Card.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { LiveReadState } from '../../../components/LiveReadState.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { Skeleton } from '../../../components/Skeleton.tsx'
import { StatStrip, type StatItem } from '../../../components/StatStrip.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { ApiError, apiGet } from '../../../lib/api-client.ts'
import { formatDateTime } from '../../../lib/formatters.ts'
import { hostServiceTone } from '../../../lib/host-services.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import {
  buildBreadcrumbs,
  extractErrorMessage,
  type AccountHomePayload,
  type WorkspacePageProps,
} from './shared.tsx'
import { stateLabel } from '../../../lib/state-labels.ts'
import './messages.ts'

interface ServerInformationPayload {
  readonly context: { readonly accountId: string }
  readonly plan: string
  readonly hostname: string | null
  readonly panelVersion: string | null
  readonly os: {
    readonly id: string
    readonly version: string
    readonly arch: string
    readonly kernel: string
  }
  readonly primaryDomain: string
  readonly versions: {
    readonly nginx: string | null
    readonly apache: string | null
    readonly mariadb: string | null
    readonly postgresql: string | null
    readonly perl: string | null
    readonly python: string | null
  }
  readonly paths: {
    readonly sendmail: string
    readonly perl: string
  }
  readonly services: readonly {
    readonly id: string
    readonly label: string
    readonly state: string
  }[] | null
}

function FactItem({ label, value, mono = false }: {
  readonly label: string
  readonly value: string | null | undefined
  readonly mono?: boolean
}) {
  return (
    <div className="min-w-0 space-y-2 wrap-anywhere">
      <dt className="text-[12px] leading-(--ds-lh-12) text-text-2">{label}</dt>
      <dd className={`text-[14px] leading-(--ds-lh-14) text-text ${mono ? 'font-mono' : ''}`}>
        {value ? <Bdi>{value}</Bdi> : '—'}
      </dd>
    </div>
  )
}

export function ServerInfoPage({ surface, section, page }: WorkspacePageProps) {
  const { locale, t, tPage, tSection } = useI18n()

  const { data, loading, stale, error: loadError, reload } = useLiveResource(async (signal) => {
    const [home, info] = await Promise.allSettled([
      apiGet<AccountHomePayload>('/api/account/home', { signal }),
      apiGet<ServerInformationPayload>('/api/account/server-information', { signal }),
    ])
    if (home.status === 'rejected') throw home.reason
    if (info.status === 'fulfilled') return { home: home.value, serverInfo: info.value, hostFailure: null }
    if (info.reason instanceof DOMException && info.reason.name === 'AbortError') throw info.reason
    return { home: home.value, serverInfo: null, hostFailure: info.reason }
  })
  const home = stale ? null : data?.home ?? null
  const serverInfo = stale ? null : data?.serverInfo ?? null
  const hostError = data?.hostFailure ? extractErrorMessage(data.hostFailure, locale).message : null
  const gated = data?.hostFailure instanceof ApiError && data.hostFailure.hostGated
  const error = stale ? { message: t('states.stale'), unknownOutcome: false }
    : loadError ? extractErrorMessage(loadError, locale) : null
  const [refreshing, setRefreshing] = useState(false)
  const loadInfo = async () => {
    setRefreshing(true)
    await reload()
    setRefreshing(false)
  }

  const pageTitle = tPage(surface, page.id, page.name)
  const sectionTitle = tSection(surface, section.id, section.name)
  const breadcrumbs = useMemo(
    () => buildBreadcrumbs(surface, sectionTitle, pageTitle, page.route),
    [surface, sectionTitle, pageTitle, page.route],
  )

  const stats = useMemo<StatItem[]>(() => [
    {
      id: 'primary-domain',
      label: translate(locale, 'xpanelGeneral.serverInfo.primaryDomain'),
      value: home?.account.primaryDomain ? <Bdi>{home.account.primaryDomain}</Bdi> : '—',
      helper: home?.account.username ? <Bdi>{home.account.username}</Bdi> : undefined,
    },
    {
      id: 'plan',
      label: translate(locale, 'xpanelGeneral.serverInfo.hostingPlan'),
      value: serverInfo?.plan ?? home?.plan.name ?? '—',
      badge: home?.account.status
        ? { tone: home.account.status === 'active' ? 'ok' : 'warn', label: stateLabel(locale, home.account.status) }
        : undefined,
    },
    {
      id: 'php',
      label: translate(locale, 'xpanelGeneral.common.defaultPhp'),
      value: home?.usage?.phpVersion ? <Bdi>{home.usage.phpVersion}</Bdi> : t('common.unavailable'),
      badge: home?.usage?.phpVersion
        ? { tone: 'info', label: 'FPM' }
        : { tone: 'neutral', label: t('states.hostGated') },
    },
    {
      id: 'panel',
      label: translate(locale, 'xpanelGeneral.serverInfo.panelVersion'),
      value: serverInfo?.panelVersion ? <Bdi>{serverInfo.panelVersion}</Bdi> : t('common.unavailable'),
      helper: serverInfo?.hostname ? <Bdi>{serverInfo.hostname}</Bdi> : undefined,
    },
  ], [home, locale, serverInfo, t])

  const osString = serverInfo ? `${serverInfo.os.id} ${serverInfo.os.version}` : null

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={
          home
            ? <LiveReadState state={serverInfo ? 'verified' : gated ? 'host-gated' : 'unavailable'} detail={gated ? hostError ?? undefined : undefined} />
            : error
              ? <LiveReadState state="unavailable" />
              : undefined
        }
        primaryAction={{
          label: refreshing ? translate(locale, 'xpanelGeneral.common.refreshing') : t('common.refresh'),
          icon: <RefreshCw className="size-4" aria-hidden="true" />,
          disabled: refreshing || loading,
          onClick: () => { void loadInfo() },
        }}
      />

      {loading && !home ? (
        <div className="space-y-6" aria-busy="true">
          <div className="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-4 gap-4">
            <Skeleton heightClass="h-28" />
            <Skeleton heightClass="h-28" />
            <Skeleton heightClass="h-28" />
            <Skeleton heightClass="h-28" />
          </div>
          <div className="grid grid-cols-1 lg:grid-cols-2 gap-6">
            <Skeleton heightClass="h-64" />
            <Skeleton heightClass="h-64" />
          </div>
        </div>
      ) : error && !home ? (
        <ErrorState
          message={error.message}
          unknownOutcome={error.unknownOutcome}
          onRetry={reload}
        />
      ) : home ? (
        <>
          <StatStrip items={stats} />

          {hostError && !gated && (
            <ErrorState
              title={translate(locale, 'xpanelGeneral.serverInfo.hostEnvironmentDetailsUnavailable')}
              message={hostError}
              onRetry={loadInfo}
            />
          )}

          <div className="grid grid-cols-1 lg:grid-cols-2 gap-6 items-start">
            <div className="space-y-6">
              <Card>
                <CardHeader title={translate(locale, 'xpanelGeneral.serverInfo.hostNetworkIdentity')} />
                <CardBody>
                  <dl className="grid grid-cols-2 gap-4">
                    <FactItem label={translate(locale, 'xpanelGeneral.serverInfo.hostname')} value={serverInfo?.hostname} mono />
                    <FactItem label={translate(locale, 'xpanelGeneral.serverInfo.operatingSystem')} value={osString} mono />
                    <FactItem label={translate(locale, 'xpanelGeneral.serverInfo.architecture')} value={serverInfo?.os.arch} mono />
                    <FactItem label={translate(locale, 'xpanelGeneral.serverInfo.kernel')} value={serverInfo?.os.kernel} mono />
                    <FactItem label={translate(locale, 'xpanelGeneral.serverInfo.sharedDedicatedIpv4')} value={home.account.ipv4} mono />
                    <FactItem label={translate(locale, 'xpanelGeneral.serverInfo.ipv6Address')} value={home.account.ipv6 ?? t('common.none')} mono />
                    <FactItem label={translate(locale, 'xpanelGeneral.common.accountUsername')} value={home.account.username} mono />
                    <FactItem
                      label="UID / GID"
                      value={`${String(home.account.uid)} / ${String(home.account.gid)}`}
                      mono
                    />
                    <FactItem label={translate(locale, 'xpanelGeneral.serverInfo.homeDirectory')} value={home.account.home} mono />
                    <FactItem label={translate(locale, 'xpanelGeneral.serverInfo.shellAccess')} value={home.account.shell} mono />
                  </dl>
                </CardBody>
              </Card>
              <Card>
                <CardHeader title={translate(locale, 'xpanelGeneral.serverInfo.accountProvisioningMetadata')} />
                <CardBody>
                  <dl className="grid grid-cols-2 gap-4">
                    <FactItem label={translate(locale, 'xpanelGeneral.serverInfo.created')} value={formatDateTime(home.account.createdAt, locale)} />
                    <FactItem
                      label={translate(locale, 'xpanelGeneral.serverInfo.activeConfigGeneration')}
                      value={home.generationId !== null ? String(home.generationId) : '—'}
                      mono
                    />
                    <FactItem
                      label={translate(locale, 'xpanelGeneral.serverInfo.generationActivated')}
                      value={home.generationActivatedAt ? formatDateTime(home.generationActivatedAt, locale) : '—'}
                    />
                  </dl>
                </CardBody>
              </Card>
            </div>

            {serverInfo && <Card>
              <CardHeader title={translate(locale, 'xpanelGeneral.serverInfo.softwareVersionsBinaryPaths')} />
              <CardBody className="space-y-6">
                <dl className="grid grid-cols-2 gap-4">
                  <FactItem label="Nginx" value={serverInfo?.versions.nginx ?? t('common.unavailable')} mono />
                  <FactItem label="Apache" value={serverInfo?.versions.apache ?? t('common.unavailable')} mono />
                  <FactItem label="MariaDB" value={serverInfo?.versions.mariadb ?? t('common.unavailable')} mono />
                  <FactItem label="PostgreSQL" value={serverInfo?.versions.postgresql ?? t('common.unavailable')} mono />
                  <FactItem label="Perl" value={serverInfo?.versions.perl ?? t('common.unavailable')} mono />
                  <FactItem label="Python" value={serverInfo?.versions.python ?? t('common.unavailable')} mono />
                  <FactItem label={translate(locale, 'xpanelGeneral.serverInfo.sendmailPath')} value={serverInfo?.paths.sendmail} mono />
                  <FactItem label={translate(locale, 'xpanelGeneral.serverInfo.perlPath')} value={serverInfo?.paths.perl} mono />
                </dl>

                {serverInfo && !serverInfo.services && (
                  <p className="pt-4 border-t border-line text-[13px] leading-(--ds-lh-13) text-text-2">
                    {translate(locale, 'xpanelGeneral.serverInfo.serverDidNotReportServices')}
                  </p>
                )}
                {serverInfo?.services && serverInfo.services.length > 0 && (
                  <div className="pt-4 border-t border-line space-y-3">
                    <h3 className="text-[14px] leading-[22px] font-semibold text-text">
                      {translate(locale, 'xpanelGeneral.serverInfo.hostServices')}
                    </h3>
                    <div className="grid grid-cols-2 gap-4 @min-[64rem]/page:grid-cols-3">
                      {serverInfo.services.map(svc => {
                        return (
                          <div key={svc.id} className="flex min-w-0 flex-col items-start gap-2 rounded-control border border-line bg-subtle px-3 py-2">
                            <span className="max-w-full wrap-anywhere text-[13px] leading-(--ds-lh-13) font-medium text-text">{svc.label}</span>
                            <StatusBadge tone={hostServiceTone(svc.state)} label={stateLabel(locale, svc.state)} />
                          </div>
                        )
                      })}
                    </div>
                  </div>
                )}
              </CardBody>
            </Card>}
          </div>

        </>
      ) : null}
    </div>
  )
}

export default ServerInfoPage
