import { RefreshCw } from 'lucide-react'
import { useCallback, useEffect, useMemo, useState } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
import { Card, CardBody, CardHeader } from '../../../components/Card.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { LiveReadState } from '../../../components/LiveReadState.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { Skeleton } from '../../../components/Skeleton.tsx'
import { StatStrip, type StatItem } from '../../../components/StatStrip.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { apiGet } from '../../../lib/api-client.ts'
import { formatDateTime, formatNumber } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import {
  bi,
  buildBreadcrumbs,
  extractErrorMessage,
  type AccountHomePayload,
  type WorkspacePageProps,
} from './shared.tsx'

interface ServerInformationPayload {
  readonly context: { readonly accountId: string }
  readonly plan: string
  readonly hostname: string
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
    <div className="space-y-1">
      <dt className="text-[12px] leading-[18px] text-muted">{label}</dt>
      <dd className={`m-0 text-[14px] leading-[22px] text-text break-all ${mono ? 'font-mono' : ''}`}>
        {value ? <Bdi>{value}</Bdi> : '—'}
      </dd>
    </div>
  )
}

export function ServerInfoPage({ surface, section, page }: WorkspacePageProps) {
  const { locale, t, tPage, tSection } = useI18n()

  const [home, setHome] = useState<AccountHomePayload | null>(null)
  const [serverInfo, setServerInfo] = useState<ServerInformationPayload | null>(null)
  const [hostError, setHostError] = useState<string | null>(null)
  const [loading, setLoading] = useState(true)
  const [refreshing, setRefreshing] = useState(false)
  const [error, setError] = useState<{ message: string; unknownOutcome: boolean } | null>(null)

  const pageTitle = tPage(surface, page.id, page.name)
  const sectionTitle = tSection(surface, section.id, section.name)
  const breadcrumbs = useMemo(
    () => buildBreadcrumbs(surface, sectionTitle, pageTitle, page.route),
    [surface, sectionTitle, pageTitle, page.route],
  )

  const loadInfo = useCallback(async (isRefresh = false, signal?: AbortSignal) => {
    if (isRefresh) setRefreshing(true)
    else setLoading(true)
    setError(null)
    setHostError(null)
    try {
      const homeRes = await apiGet<AccountHomePayload>('/api/account/home', { signal })
      if (signal?.aborted) return
      setHome(homeRes)

      try {
        const infoRes = await apiGet<ServerInformationPayload>('/api/account/server-information', { signal })
        if (!signal?.aborted) setServerInfo(infoRes)
      } catch (infoErr) {
        if (infoErr instanceof DOMException && infoErr.name === 'AbortError') return
        setServerInfo(null)
        setHostError(extractErrorMessage(infoErr, locale).message)
      }
    } catch (err) {
      if (err instanceof DOMException && err.name === 'AbortError') return
      setError(extractErrorMessage(err, locale))
    } finally {
      if (!signal?.aborted) {
        setLoading(false)
        setRefreshing(false)
      }
    }
  }, [locale])

  useEffect(() => {
    const controller = new AbortController()
    void loadInfo(false, controller.signal)
    return () => controller.abort()
  }, [loadInfo])

  const stats = useMemo<StatItem[]>(() => [
    {
      id: 'primary-domain',
      label: bi(locale, 'Primary domain', 'النطاق الرئيسي'),
      value: home?.account.primaryDomain ? <Bdi>{home.account.primaryDomain}</Bdi> : '—',
      helper: home?.account.username ? <Bdi>{home.account.username}</Bdi> : undefined,
    },
    {
      id: 'plan',
      label: bi(locale, 'Hosting plan', 'خطة الاستضافة'),
      value: serverInfo?.plan ?? home?.plan.name ?? '—',
      badge: home?.account.status
        ? { tone: home.account.status === 'active' ? 'ok' : 'warn', label: home.account.status }
        : undefined,
    },
    {
      id: 'php',
      label: bi(locale, 'Default PHP', 'إصدار PHP الافتراضي'),
      value: home?.usage?.phpVersion ? <Bdi>{home.usage.phpVersion}</Bdi> : t('common.unavailable'),
      badge: home?.usage?.phpVersion
        ? { tone: 'info', label: 'FPM' }
        : { tone: 'neutral', label: t('states.hostGated') },
    },
    {
      id: 'panel',
      label: bi(locale, 'Panel version', 'إصدار اللوحة'),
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
            ? <LiveReadState state={serverInfo ? 'verified' : 'host-gated'} />
            : error
              ? <LiveReadState state="unavailable" />
              : undefined
        }
        primaryAction={{
          label: refreshing ? bi(locale, 'Refreshing...', 'جارٍ التحديث...') : t('common.refresh'),
          icon: <RefreshCw className="size-4" aria-hidden="true" />,
          disabled: refreshing || loading,
          onClick: () => { void loadInfo(true) },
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
          onRetry={() => { void loadInfo(false) }}
        />
      ) : home ? (
        <>
          <StatStrip items={stats} />

          {hostError && (
            <ErrorState
              title={bi(locale, 'Host environment details unavailable', 'تفاصيل بيئة الخادم غير متاحة حالياً')}
              message={hostError}
              onRetry={() => { void loadInfo(true) }}
            />
          )}

          <div className="grid grid-cols-1 lg:grid-cols-2 gap-6 items-start">
            <Card>
              <CardHeader
                title={bi(locale, 'Host & network identity', 'هوية الخادم والشبكة')}
                actions={<LiveReadState state={serverInfo ? 'verified' : 'host-gated'} />}
              />
              <CardBody>
                <dl className="grid grid-cols-1 sm:grid-cols-2 gap-4 m-0">
                  <FactItem label={bi(locale, 'Hostname', 'اسم الخادم')} value={serverInfo?.hostname} mono />
                  <FactItem label={bi(locale, 'Operating system', 'نظام التشغيل')} value={osString} mono />
                  <FactItem label={bi(locale, 'Architecture', 'المعمارية')} value={serverInfo?.os.arch} mono />
                  <FactItem label={bi(locale, 'Kernel', 'النواة')} value={serverInfo?.os.kernel} mono />
                  <FactItem label={bi(locale, 'Shared / Dedicated IPv4', 'عنوان IPv4')} value={home.account.ipv4} mono />
                  <FactItem label={bi(locale, 'IPv6 address', 'عنوان IPv6')} value={home.account.ipv6 ?? t('common.none')} mono />
                  <FactItem label={bi(locale, 'Account username', 'اسم المستخدم')} value={home.account.username} mono />
                  <FactItem
                    label="UID / GID"
                    value={`${formatNumber(home.account.uid, locale)} / ${formatNumber(home.account.gid, locale)}`}
                    mono
                  />
                  <FactItem label={bi(locale, 'Home directory', 'المجلد الرئيسي')} value={home.account.home} mono />
                  <FactItem label={bi(locale, 'Shell access', 'صلاحية الطرفية')} value={home.account.shell} mono />
                </dl>
              </CardBody>
            </Card>

            <Card>
              <CardHeader
                title={bi(locale, 'Software versions & binary paths', 'إصدارات البرامج والمسارات')}
                actions={<LiveReadState state={serverInfo ? 'verified' : 'host-gated'} />}
              />
              <CardBody className="space-y-6">
                <dl className="grid grid-cols-1 sm:grid-cols-2 gap-4 m-0">
                  <FactItem label="Nginx" value={serverInfo?.versions.nginx ?? t('common.unavailable')} mono />
                  <FactItem label="Apache" value={serverInfo?.versions.apache ?? t('common.unavailable')} mono />
                  <FactItem label="MariaDB" value={serverInfo?.versions.mariadb ?? t('common.unavailable')} mono />
                  <FactItem label="PostgreSQL" value={serverInfo?.versions.postgresql ?? t('common.unavailable')} mono />
                  <FactItem label="Perl" value={serverInfo?.versions.perl ?? t('common.unavailable')} mono />
                  <FactItem label="Python" value={serverInfo?.versions.python ?? t('common.unavailable')} mono />
                  <FactItem label={bi(locale, 'Sendmail path', 'مسار Sendmail')} value={serverInfo?.paths.sendmail} mono />
                  <FactItem label={bi(locale, 'Perl path', 'مسار Perl')} value={serverInfo?.paths.perl} mono />
                </dl>

                {serverInfo?.services && serverInfo.services.length > 0 && (
                  <div className="pt-4 border-t border-line space-y-3">
                    <h3 className="m-0 text-[14px] leading-[22px] font-semibold text-text">
                      {bi(locale, 'Host services', 'خدمات الخادم')}
                    </h3>
                    <div className="grid grid-cols-1 sm:grid-cols-2 gap-3">
                      {serverInfo.services.map(svc => {
                        const healthy = svc.state === 'active' || svc.state === 'running'
                        return (
                          <div key={svc.id} className="flex items-center justify-between gap-2 rounded-control border border-line bg-subtle px-3 py-2">
                            <span className="text-[13px] leading-[20px] font-medium text-text">{svc.label}</span>
                            <StatusBadge tone={healthy ? 'ok' : 'warn'} label={svc.state} />
                          </div>
                        )
                      })}
                    </div>
                  </div>
                )}
              </CardBody>
            </Card>
          </div>

          <Card>
            <CardHeader title={bi(locale, 'Account provisioning metadata', 'بيانات تهيئة الحساب')} />
            <CardBody>
              <dl className="grid grid-cols-1 sm:grid-cols-3 gap-4 m-0">
                <FactItem label={bi(locale, 'Created at', 'تاريخ الإنشاء')} value={formatDateTime(home.account.createdAt, locale)} />
                <FactItem
                  label={bi(locale, 'Active config generation', 'رقم جيل التهيئة النشط')}
                  value={home.generationId !== null ? formatNumber(home.generationId, locale) : '—'}
                  mono
                />
                <FactItem
                  label={bi(locale, 'Generation activated', 'تاريخ تفعيل الجيل')}
                  value={home.generationActivatedAt ? formatDateTime(home.generationActivatedAt, locale) : '—'}
                />
              </dl>
            </CardBody>
          </Card>
        </>
      ) : null}
    </div>
  )
}

export default ServerInfoPage
