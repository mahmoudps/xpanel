import { ExternalLink, RefreshCw, ShieldCheck } from 'lucide-react'
import { useMemo, useState } from 'react'
import { Link } from 'react-router'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Card, CardBody, CardHeader } from '../../../components/Card.tsx'
import { DataTable, type DataTableColumn, type RowAction } from '../../../components/DataTable.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { LiveReadState } from '../../../components/LiveReadState.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { Skeleton, TableSkeleton } from '../../../components/Skeleton.tsx'
import { StatStrip, type StatItem } from '../../../components/StatStrip.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { apiGet } from '../../../lib/api-client.ts'
import { formatDateTime, formatNumber } from '../../../lib/formatters.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import type { LocaleCode } from '../../../lib/types.ts'
import {
  buildBreadcrumbs,
  extractErrorMessage,
  type AccountHomePayload,
  type WorkspacePageProps,
} from './shared.tsx'
import './messages.ts'

type HealthState = 'ok' | 'problem' | 'unavailable'
type HealthCheckId = 'dns' | 'http' | 'certificate' | 'php'

interface HealthCheck {
  readonly id: HealthCheckId
  readonly state: HealthState
  readonly cause: string
  readonly fix: string
  readonly detail: Record<string, unknown>
}

interface SiteHealthDomain {
  readonly domainId: string
  readonly name: string
  readonly kind: string
  readonly checks: readonly HealthCheck[]
}

interface SiteHealthView {
  readonly context: { readonly accountId: string }
  readonly checkedAt: string
  readonly domains: readonly SiteHealthDomain[]
  readonly total: number
  readonly truncated: boolean
  readonly scope: {
    readonly dns: string
    readonly http: string
    readonly certificate: string
    readonly php: string
  }
}

interface HealthFindingRow {
  readonly id: string
  readonly domainName: string
  readonly domainKind: string
  readonly checkId: HealthCheckId
  readonly state: HealthState
  readonly cause: string
  readonly fix: string
  readonly detail: Record<string, unknown>
}

function checkLabel(checkId: HealthCheckId, locale: LocaleCode): string {
  switch (checkId) {
    case 'dns':
      return 'DNS'
    case 'http':
      return translate(locale, 'xpanelGeneral.siteHealth.httpResponse')
    case 'certificate':
      return translate(locale, 'xpanelGeneral.siteHealth.sslCertificate')
    case 'php':
      return 'PHP'
  }
}

function causeLabel(cause: string, detail: Record<string, unknown>, locale: LocaleCode): string {
  switch (cause) {
    case 'matches':
      return translate(locale, 'xpanelGeneral.siteHealth.dnsRecordsMatchAccountIp')
    case 'lookup_failed':
      return translate(locale, 'xpanelGeneral.siteHealth.dnsResolverLookupFailed')
    case 'name_not_found':
      return translate(locale, 'xpanelGeneral.siteHealth.domainNameReturnedNxdomain')
    case 'no_address':
      return translate(locale, 'xpanelGeneral.siteHealth.noAaaaRecordsFound')
    case 'points_elsewhere':
      return translate(locale, 'xpanelGeneral.siteHealth.recordPointsDifferentIpv4Address')
    case 'no_ipv4':
      return translate(locale, 'xpanelGeneral.siteHealth.missingIpv4Record')
    case 'ipv6_unexpected':
      return translate(locale, 'xpanelGeneral.siteHealth.unexpectedAaaaRecordFound')
    case 'ipv6_points_elsewhere':
      return translate(locale, 'xpanelGeneral.siteHealth.aaaaRecordPointsDifferentIpv6')
    case 'no_ipv6':
      return translate(locale, 'xpanelGeneral.siteHealth.missingAaaaIpv6Record')
    case 'extra_addresses':
      return translate(locale, 'xpanelGeneral.siteHealth.multipleIpAddressesReturnedDomain')
    case 'reachable': {
      const code = typeof detail.status === 'number' ? ` (${detail.status})` : ''
      return translate(locale, 'xpanelGeneral.siteHealth.backendRespondedNormallyCode', { code })
    }
    case 'client_error': {
      const code = typeof detail.status === 'number' ? ` (${detail.status})` : ''
      return translate(locale, 'xpanelGeneral.siteHealth.siteReturnedClientErrorCode', { code })
    }
    case 'server_error': {
      const code = typeof detail.status === 'number' ? ` (${detail.status})` : ''
      return translate(locale, 'xpanelGeneral.siteHealth.siteReturnedServerErrorCode', { code })
    }
    case 'redirect_site':
      return translate(locale, 'xpanelGeneral.siteHealth.redirectDomainNoLocalDocument')
    case 'site_unresolved':
      return translate(locale, 'xpanelGeneral.siteHealth.siteTargetCouldNotResolved')
    case 'inactive_site':
      return translate(locale, 'xpanelGeneral.siteHealth.siteCurrentlyInactiveSuspended')
    case 'proxied_site':
      return translate(locale, 'xpanelGeneral.siteHealth.anotherServerAnswersSiteResponse')
    case 'probe_failed':
      return translate(locale, 'xpanelGeneral.siteHealth.localBackendProbeCouldNot')
    case 'missing':
      return translate(locale, 'xpanelGeneral.siteHealth.noSavedSslCertificateCovers')
    case 'invalid_record':
      return translate(locale, 'xpanelGeneral.siteHealth.certificateExpiryDateRecordInvalid')
    case 'expired':
      return translate(locale, 'xpanelGeneral.siteHealth.sslCertificateHasExpired')
    case 'expiring': {
      const days = typeof detail.daysLeft === 'number' ? detail.daysLeft : null
      return days !== null
        ? translate(locale, 'xpanelGeneral.siteHealth.certificateExpiresDaysDays', { days })
        : translate(locale, 'xpanelGeneral.siteHealth.certificateExpiringSoon')
    }
    case 'valid': {
      const days = typeof detail.daysLeft === 'number' ? detail.daysLeft : null
      return days !== null
        ? translate(locale, 'xpanelGeneral.siteHealth.validCertificateDaysDaysRemaining', { days })
        : translate(locale, 'xpanelGeneral.siteHealth.validCertificate')
    }
    case 'not_php':
      return translate(locale, 'xpanelGeneral.siteHealth.staticProxySitePhpNot')
    case 'supported': {
      const ver = typeof detail.version === 'string' ? `PHP ${detail.version}` : 'PHP'
      return translate(locale, 'xpanelGeneral.siteHealth.verSupported', { ver })
    }
    case 'unsupported': {
      const ver = typeof detail.version === 'string' ? `PHP ${detail.version}` : 'PHP'
      return translate(locale, 'xpanelGeneral.siteHealth.verNotSupportedHostVersions', { ver })
    }
    case 'not_installed': {
      const ver = typeof detail.version === 'string' ? `PHP ${detail.version}` : 'PHP'
      return translate(locale, 'xpanelGeneral.siteHealth.verSelectedButNotInstalled', { ver })
    }
    case 'runtime_unread':
      return translate(locale, 'xpanelGeneral.siteHealth.phpRuntimeServerCouldNot')
    default:
      return cause
  }
}

export function SiteHealthPage({ surface, section, page }: WorkspacePageProps) {
  const { locale, t, tPage, tSection } = useI18n()
  const { pushToast } = useToast()

  const { data, loading, error: loadError, reload } = useLiveResource(async (signal) => {
    const [homeRes, healthRes] = await Promise.all([
      apiGet<AccountHomePayload>('/api/account/home', { signal }),
      apiGet<SiteHealthView>('/api/account/site-health', { signal }),
    ])
    return { home: homeRes, health: healthRes }
  })
  const home = data?.home ?? null
  const health = data?.health ?? null
  const error = loadError ? extractErrorMessage(loadError, locale) : null
  const [checking, setChecking] = useState(false)
  const [problemsOnly, setProblemsOnly] = useState(false)

  const pageTitle = tPage(surface, page.id, page.name)
  const sectionTitle = tSection(surface, section.id, section.name)
  const breadcrumbs = useMemo(
    () => buildBreadcrumbs(surface, sectionTitle, pageTitle, page.route),
    [surface, sectionTitle, pageTitle, page.route],
  )

  const runHealthCheck = async () => {
    setChecking(true)
    try {
      const healthRes = await apiGet<SiteHealthView>('/api/account/site-health?fresh=true')
      await reload()
      const problems = healthRes.domains.reduce(
        (sum, d) => sum + d.checks.filter(c => c.state === 'problem').length,
        0,
      )
      pushToast({
        title: translate(locale, 'xpanelGeneral.siteHealth.healthCheckCompleted'),
        description: problems === 0
          ? translate(locale, 'xpanelGeneral.siteHealth.noIssuesFoundAcrossChecked')
          : translate(locale, 'xpanelGeneral.siteHealth.problemsIssueSNeedAttention', { problems: formatNumber(problems, locale) }),
        tone: problems === 0 ? 'ok' : 'warn',
      })
    } catch (err) {
      const parsed = extractErrorMessage(err, locale)
      pushToast({ title: parsed.message, tone: parsed.unknownOutcome ? 'warn' : 'bad' })
    } finally {
      setChecking(false)
    }
  }

  const allFindings = useMemo<HealthFindingRow[]>(() => {
    if (!health) return []
    const rows: HealthFindingRow[] = []
    for (const domain of health.domains) {
      for (const check of domain.checks) {
        rows.push({
          id: `${domain.domainId}-${check.id}`,
          domainName: domain.name,
          domainKind: domain.kind,
          checkId: check.id,
          state: check.state,
          cause: check.cause,
          fix: check.fix,
          detail: check.detail,
        })
      }
    }
    return rows
  }, [health])

  const visibleFindings = useMemo(
    () => (problemsOnly ? allFindings.filter(row => row.state === 'problem') : allFindings),
    [allFindings, problemsOnly],
  )

  const okCount = useMemo(() => allFindings.filter(r => r.state === 'ok').length, [allFindings])
  const problemCount = useMemo(() => allFindings.filter(r => r.state === 'problem').length, [allFindings])

  const stats = useMemo<StatItem[]>(() => [
    {
      id: 'domains-checked',
      label: translate(locale, 'xpanelGeneral.siteHealth.domainsChecked'),
      value: health ? formatNumber(health.domains.length, locale) : formatNumber(home?.domains.length ?? 0, locale),
      helper: health?.truncated
        ? translate(locale, 'xpanelGeneral.siteHealth.showingFirstDomainscountTotal', { domainsCount: formatNumber(health.domains.length, locale), total: formatNumber(health.total, locale) })
        : undefined,
    },
    {
      id: 'healthy',
      label: translate(locale, 'xpanelGeneral.siteHealth.passingChecks'),
      value: health ? formatNumber(okCount, locale) : '—',
      badge: health ? { tone: 'ok', label: t('common.active') } : undefined,
    },
    {
      id: 'problems',
      label: translate(locale, 'xpanelGeneral.siteHealth.issuesFound'),
      value: health ? formatNumber(problemCount, locale) : '—',
      badge: health
        ? {
            tone: problemCount > 0 ? 'bad' : 'ok',
            label: problemCount > 0 ? translate(locale, 'xpanelGeneral.siteHealth.actionNeeded') : translate(locale, 'xpanelGeneral.siteHealth.allClear'),
          }
        : undefined,
    },
    {
      id: 'checked-at',
      label: translate(locale, 'xpanelGeneral.siteHealth.lastChecked'),
      value: health ? <Bdi>{formatDateTime(health.checkedAt, locale)}</Bdi> : '—',
      helper: translate(locale, 'xpanelGeneral.siteHealth.readonlyProbes'),
    },
  ], [health, home?.domains.length, locale, okCount, problemCount, t])

  const columns = useMemo<DataTableColumn<HealthFindingRow>[]>(() => [
    {
      id: 'domain',
      header: translate(locale, 'xpanelGeneral.common.domain'),
      sortValue: row => row.domainName,
      mobileRole: 'primary',
      cell: row => (
        <span className="font-mono text-[14px] leading-[22px] font-semibold text-text">
          <Bdi>{row.domainName}</Bdi>
        </span>
      ),
    },
    {
      id: 'check',
      header: translate(locale, 'xpanelGeneral.siteHealth.check'),
      sortValue: row => row.checkId,
      mobileRole: 'secondary',
      cell: row => <span className="font-medium text-text-2">{checkLabel(row.checkId, locale)}</span>,
    },
    {
      id: 'result',
      header: translate(locale, 'xpanelGeneral.siteHealth.result'),
      sortValue: row => row.state,
      mobileRole: 'metric',
      cell: row => (
        <StatusBadge
          tone={row.state === 'ok' ? 'ok' : row.state === 'problem' ? 'bad' : 'neutral'}
          label={
            row.state === 'ok'
              ? translate(locale, 'xpanelGeneral.siteHealth.healthy')
              : row.state === 'problem'
                ? translate(locale, 'xpanelGeneral.siteHealth.problem')
                : t('common.unavailable')
          }
        />
      ),
    },
    {
      id: 'details',
      header: t('common.details'),
      cell: row => (
        <span className="text-[13px] leading-[20px] text-text-2">
          {causeLabel(row.cause, row.detail, locale)}
        </span>
      ),
    },
  ], [locale, t])

  const rowActions = useMemo<readonly RowAction<HealthFindingRow>[]>(() => [
    {
      id: 'fix',
      action: row => (
        <Link
          to={`${row.fix}?domain=${encodeURIComponent(row.domainName)}`}
          className={`ds-btn ds-btn--sm ${row.state === 'problem' ? 'ds-btn--primary' : 'ds-btn--secondary'}`}
        >
          <span>{row.state === 'problem' ? translate(locale, 'xpanelGeneral.siteHealth.fixIssue') : translate(locale, 'xpanelGeneral.siteHealth.openTool')}</span>
          <ExternalLink className="size-3.5" aria-hidden="true" />
        </Link>
      ),
    },
  ], [locale])

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={health ? <LiveReadState state="verified" /> : error ? <LiveReadState state="unavailable" /> : undefined}
        primaryAction={{
          label: checking ? translate(locale, 'xpanelGeneral.siteHealth.checking') : translate(locale, 'xpanelGeneral.siteHealth.checkAgain'),
          icon: <RefreshCw className="size-4" aria-hidden="true" />,
          disabled: checking || loading,
          onClick: () => { void runHealthCheck() },
        }}
      />

      {loading && !health ? (
        <div className="space-y-6" aria-busy="true">
          <div className="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-4 gap-4">
            <Skeleton heightClass="h-28" />
            <Skeleton heightClass="h-28" />
            <Skeleton heightClass="h-28" />
            <Skeleton heightClass="h-28" />
          </div>
          <TableSkeleton rows={6} columns={5} />
        </div>
      ) : error && !health ? (
        <ErrorState
          message={error.message}
          unknownOutcome={error.unknownOutcome}
          onRetry={reload}
        />
      ) : health ? (
        <>
          <StatStrip items={stats} />

          <DataTable
            rows={visibleFindings}
            columns={columns}
            rowActions={rowActions}
            getRowId={row => row.id}
            getRowLabel={row => `${row.domainName} ${row.checkId}`}
            searchable
            searchPlaceholder={translate(locale, 'xpanelGeneral.siteHealth.searchDomainCheck')}
            searchMatcher={(row, q) =>
              row.domainName.toLowerCase().includes(q)
              || checkLabel(row.checkId, locale).toLowerCase().includes(q)
              || causeLabel(row.cause, row.detail, locale).toLowerCase().includes(q)
            }
            pageSize={25}
            toolbarExtra={
              <div className="flex items-center gap-2">
                <Button
                  variant={!problemsOnly ? 'primary' : 'secondary'}
                  size="sm"
                  onClick={() => setProblemsOnly(false)}
                >
                  {translate(locale, 'xpanelGeneral.siteHealth.allAllfindingscount', { allFindingsCount: formatNumber(allFindings.length, locale) })}
                </Button>
                <Button
                  variant={problemsOnly ? 'primary' : 'secondary'}
                  size="sm"
                  onClick={() => setProblemsOnly(true)}
                >
                  {translate(locale, 'xpanelGeneral.siteHealth.issuesProblemcount', { problemCount: formatNumber(problemCount, locale) })}
                </Button>
              </div>
            }
            emptyTitle={
              problemsOnly
                ? translate(locale, 'xpanelGeneral.siteHealth.noHealthIssuesDetected')
                : translate(locale, 'xpanelGeneral.siteHealth.noDomainsCheck')
            }
            emptyDescription={
              problemsOnly
                ? translate(locale, 'xpanelGeneral.siteHealth.allCheckedDnsHttpSsl')
                : translate(locale, 'xpanelGeneral.siteHealth.addDomainRunSiteHealth')
            }
          />

          <Card>
            <CardHeader
              title={translate(locale, 'xpanelGeneral.siteHealth.verificationScope')}
              actions={<ShieldCheck className="size-5 text-accent" aria-hidden="true" />}
            />
            <CardBody>
              <dl className="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-4 gap-4 ">
                <div>
                  <dt className="text-[12px] leading-[18px] font-semibold text-text">DNS</dt>
                  <dd className="mt-1 text-[13px] leading-[20px] text-text-2">
                    {translate(locale, 'xpanelGeneral.siteHealth.comparesAaaaRecordsSeenSystem')}
                  </dd>
                </div>
                <div>
                  <dt className="text-[12px] leading-[18px] font-semibold text-text">HTTP</dt>
                  <dd className="mt-1 text-[13px] leading-[20px] text-text-2">
                    {translate(locale, 'xpanelGeneral.siteHealth.requestsEachSiteOnceServer')}
                  </dd>
                </div>
                <div>
                  <dt className="text-[12px] leading-[18px] font-semibold text-text">SSL</dt>
                  <dd className="mt-1 text-[13px] leading-[20px] text-text-2">
                    {translate(locale, 'xpanelGeneral.siteHealth.checksSavedCertificateCoverageExpiry')}
                  </dd>
                </div>
                <div>
                  <dt className="text-[12px] leading-[18px] font-semibold text-text">PHP</dt>
                  <dd className="mt-1 text-[13px] leading-[20px] text-text-2">
                    {translate(locale, 'xpanelGeneral.siteHealth.checksSavedPhpVersionEach')}
                  </dd>
                </div>
              </dl>
            </CardBody>
          </Card>
        </>
      ) : null}
    </div>
  )
}

export default SiteHealthPage
