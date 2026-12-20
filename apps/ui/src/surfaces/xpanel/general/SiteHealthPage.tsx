import { ExternalLink, RefreshCw, ShieldCheck } from 'lucide-react'
import { useMemo, useState } from 'react'
import { Link } from 'react-router'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Card, CardBody, CardHeader } from '../../../components/Card.tsx'
import { DataTable, type DataTableColumn } from '../../../components/DataTable.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { LiveReadState } from '../../../components/LiveReadState.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { Skeleton, TableSkeleton } from '../../../components/Skeleton.tsx'
import { StatStrip, type StatItem } from '../../../components/StatStrip.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { apiGet } from '../../../lib/api-client.ts'
import { formatDateTime, formatNumber } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import type { LocaleCode } from '../../../lib/types.ts'
import {
  bi,
  buildBreadcrumbs,
  extractErrorMessage,
  type AccountHomePayload,
  type WorkspacePageProps,
} from './shared.tsx'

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
      return bi(locale, 'HTTP response', 'استجابة HTTP')
    case 'certificate':
      return bi(locale, 'SSL certificate', 'شهادة SSL')
    case 'php':
      return 'PHP'
  }
}

function causeLabel(cause: string, detail: Record<string, unknown>, locale: LocaleCode): string {
  switch (cause) {
    case 'matches':
      return bi(locale, 'DNS records match the account IP addresses', 'سجلات DNS تطابق عناوين IP للحساب')
    case 'lookup_failed':
      return bi(locale, 'DNS resolver lookup failed', 'تعذر استعلام DNS من الخادم')
    case 'name_not_found':
      return bi(locale, 'Domain name returned NXDOMAIN', 'اسم النطاق غير موجود (NXDOMAIN)')
    case 'no_address':
      return bi(locale, 'No A or AAAA records found', 'لا توجد سجلات A أو AAAA')
    case 'points_elsewhere':
      return bi(locale, 'A record points to a different IPv4 address', 'سجل A يشير إلى عنوان IPv4 مختلف')
    case 'no_ipv4':
      return bi(locale, 'Missing A (IPv4) record', 'سجل A (IPv4) مفقود')
    case 'ipv6_unexpected':
      return bi(locale, 'Unexpected AAAA record found', 'تم العثور على سجل AAAA غير متوقع')
    case 'ipv6_points_elsewhere':
      return bi(locale, 'AAAA record points to a different IPv6 address', 'سجل AAAA يشير إلى عنوان IPv6 مختلف')
    case 'no_ipv6':
      return bi(locale, 'Missing AAAA (IPv6) record', 'سجل AAAA (IPv6) مفقود')
    case 'extra_addresses':
      return bi(locale, 'Multiple IP addresses returned for domain', 'توجد عناوين IP إضافية للنطاق')
    case 'reachable': {
      const code = typeof detail.status === 'number' ? ` (${detail.status})` : ''
      return bi(locale, `Backend responded normally${code}`, `استجاب الخادم بشكل سليم${code}`)
    }
    case 'client_error': {
      const code = typeof detail.status === 'number' ? ` (${detail.status})` : ''
      return bi(locale, `Site returned a client error${code}`, `أعاد الموقع خطأ عميل${code}`)
    }
    case 'server_error': {
      const code = typeof detail.status === 'number' ? ` (${detail.status})` : ''
      return bi(locale, `Site returned a server error${code}`, `أعاد الموقع خطأ خادم${code}`)
    }
    case 'redirect_site':
      return bi(locale, 'Redirect domain (no local document root probe)', 'نطاق إعادة توجيه (لا يتطلب فحص مجلد محلي)')
    case 'site_unresolved':
      return bi(locale, 'Site target could not be resolved', 'تعذر تحديد هدف الموقع')
    case 'inactive_site':
      return bi(locale, 'Site is currently inactive or suspended', 'الموقع غير نشط أو معلّق حالياً')
    case 'proxied_site':
      return bi(locale, 'Another server answers for this site, so its response is not checked here', 'خادم آخر يجيب عن هذا الموقع، لذلك لا تُفحص استجابته من هنا')
    case 'probe_failed':
      return bi(locale, 'Local backend probe could not connect', 'تعذر الاتصال بالخادم المحلي')
    case 'missing':
      return bi(locale, 'No saved SSL certificate covers this domain', 'لا توجد شهادة SSL محفوظة تغطي هذا النطاق')
    case 'invalid_record':
      return bi(locale, 'Certificate expiry date record is invalid', 'سجل تاريخ انتهاء الشهادة غير صالح')
    case 'expired':
      return bi(locale, 'SSL certificate has expired', 'انتهت صلاحية شهادة SSL')
    case 'expiring': {
      const days = typeof detail.daysLeft === 'number' ? detail.daysLeft : null
      return days !== null
        ? bi(locale, `Certificate expires in ${days} days`, `تنتهي الشهادة خلال ${days} يوماً`)
        : bi(locale, 'Certificate is expiring soon', 'الشهادة قريبة من الانتهاء')
    }
    case 'valid': {
      const days = typeof detail.daysLeft === 'number' ? detail.daysLeft : null
      return days !== null
        ? bi(locale, `Valid certificate (${days} days remaining)`, `شهادة صالحة (${days} يوماً متبقياً)`)
        : bi(locale, 'Valid certificate', 'شهادة صالحة')
    }
    case 'not_php':
      return bi(locale, 'Static or proxy site (PHP not required)', 'موقع ثابت أو وكيل (لا يتطلب PHP)')
    case 'supported': {
      const ver = typeof detail.version === 'string' ? `PHP ${detail.version}` : 'PHP'
      return bi(locale, `${ver} is supported`, `إصدار ${ver} مدعوم`)
    }
    case 'unsupported': {
      const ver = typeof detail.version === 'string' ? `PHP ${detail.version}` : 'PHP'
      return bi(locale, `${ver} is not in supported host versions`, `إصدار ${ver} غير مدعوم على الخادم`)
    }
    case 'not_installed': {
      const ver = typeof detail.version === 'string' ? `PHP ${detail.version}` : 'PHP'
      return bi(locale, `${ver} is selected but not installed on this server`, `إصدار ${ver} محدد للموقع لكنه غير مثبّت على الخادم`)
    }
    case 'runtime_unread':
      return bi(locale, 'The PHP runtime on this server could not be read', 'تعذرت قراءة إصدار PHP المثبّت على الخادم')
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
        title: bi(locale, 'Health check completed', 'اكتمل فحص صحة المواقع'),
        description: problems === 0
          ? bi(locale, 'No issues found across checked domains.', 'لم يتم العثور على مشاكل في النطاقات المفحوصة.')
          : bi(locale, `${formatNumber(problems, locale)} issue(s) need attention.`, `تم رصد ${formatNumber(problems, locale)} مشكلة تتطلب المراجعة.`),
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
      label: bi(locale, 'Domains checked', 'النطاقات المفحوصة'),
      value: health ? formatNumber(health.domains.length, locale) : formatNumber(home?.domains.length ?? 0, locale),
      helper: health?.truncated
        ? bi(locale, `Showing first ${formatNumber(health.domains.length, locale)} of ${formatNumber(health.total, locale)}`, `عرض أول ${formatNumber(health.domains.length, locale)} من ${formatNumber(health.total, locale)}`)
        : undefined,
    },
    {
      id: 'healthy',
      label: bi(locale, 'Passing checks', 'فحوصات سليمة'),
      value: health ? formatNumber(okCount, locale) : '—',
      badge: health ? { tone: 'ok', label: t('common.active') } : undefined,
    },
    {
      id: 'problems',
      label: bi(locale, 'Issues found', 'مشاكل مرصودة'),
      value: health ? formatNumber(problemCount, locale) : '—',
      badge: health
        ? {
            tone: problemCount > 0 ? 'bad' : 'ok',
            label: problemCount > 0 ? bi(locale, 'Action needed', 'تتطلب إجراء') : bi(locale, 'All clear', 'سليم'),
          }
        : undefined,
    },
    {
      id: 'checked-at',
      label: bi(locale, 'Last checked', 'آخر فحص'),
      value: health ? <Bdi>{formatDateTime(health.checkedAt, locale)}</Bdi> : '—',
      helper: bi(locale, 'Read-only probes', 'فحص قراءة فقط'),
    },
  ], [health, home?.domains.length, locale, okCount, problemCount, t])

  const columns = useMemo<DataTableColumn<HealthFindingRow>[]>(() => [
    {
      id: 'domain',
      header: bi(locale, 'Domain', 'النطاق'),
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
      header: bi(locale, 'Check', 'الفحص'),
      sortValue: row => row.checkId,
      mobileRole: 'secondary',
      cell: row => <span className="font-medium text-text-2">{checkLabel(row.checkId, locale)}</span>,
    },
    {
      id: 'result',
      header: bi(locale, 'Result', 'النتيجة'),
      sortValue: row => row.state,
      mobileRole: 'metric',
      cell: row => (
        <StatusBadge
          tone={row.state === 'ok' ? 'ok' : row.state === 'problem' ? 'bad' : 'neutral'}
          label={
            row.state === 'ok'
              ? bi(locale, 'Healthy', 'سليم')
              : row.state === 'problem'
                ? bi(locale, 'Problem', 'مشكلة')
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
    {
      id: 'fix',
      header: bi(locale, 'Fix', 'الإصلاح'),
      align: 'end',
      mobileRole: 'actions',
      cell: row => (
        <Link
          to={`${row.fix}?domain=${encodeURIComponent(row.domainName)}`}
          className={`ds-btn ds-btn--sm ${row.state === 'problem' ? 'ds-btn--primary' : 'ds-btn--secondary'}`}
        >
          <span>{row.state === 'problem' ? bi(locale, 'Fix issue', 'إصلاح') : bi(locale, 'Open tool', 'فتح الأداة')}</span>
          <ExternalLink className="size-3.5" aria-hidden="true" />
        </Link>
      ),
    },
  ], [locale, t])

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={health ? <LiveReadState state="verified" /> : error ? <LiveReadState state="unavailable" /> : undefined}
        primaryAction={{
          label: checking ? bi(locale, 'Checking...', 'جارٍ الفحص...') : bi(locale, 'Check again', 'إعادة الفحص'),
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
            getRowId={row => row.id}
            getRowLabel={row => `${row.domainName} ${row.checkId}`}
            searchable
            searchPlaceholder={bi(locale, 'Search domain or check...', 'ابحث عن نطاق أو فحص...')}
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
                  {bi(locale, `All (${formatNumber(allFindings.length, locale)})`, `الكل (${formatNumber(allFindings.length, locale)})`)}
                </Button>
                <Button
                  variant={problemsOnly ? 'primary' : 'secondary'}
                  size="sm"
                  onClick={() => setProblemsOnly(true)}
                >
                  {bi(locale, `Issues (${formatNumber(problemCount, locale)})`, `المشاكل (${formatNumber(problemCount, locale)})`)}
                </Button>
              </div>
            }
            emptyTitle={
              problemsOnly
                ? bi(locale, 'No health issues detected', 'لم يتم رصد مشاكل')
                : bi(locale, 'No domains to check', 'لا توجد نطاقات للفحص')
            }
            emptyDescription={
              problemsOnly
                ? bi(locale, 'All checked DNS, HTTP, SSL, and PHP probes passed.', 'جميع فحوصات DNS وHTTP وSSL وPHP سليمة.')
                : bi(locale, 'Add a domain to run site health diagnostics.', 'أضف نطاقاً لتشغيل فحوصات الصحة.')
            }
          />

          <Card>
            <CardHeader
              title={bi(locale, 'Verification scope', 'نطاق التحقق')}
              actions={<ShieldCheck className="size-5 text-accent" aria-hidden="true" />}
            />
            <CardBody>
              <dl className="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-4 gap-4 ">
                <div>
                  <dt className="text-[12px] leading-[18px] font-semibold text-text">DNS</dt>
                  <dd className="mt-1 text-[13px] leading-[20px] text-text-2">
                    {bi(locale, 'Compares A and AAAA records seen by the system resolver with saved account IP addresses.', 'يقارن سجلات A وAAAA عبر محلل النظام بعناوين IP المحفوظة للحساب.')}
                  </dd>
                </div>
                <div>
                  <dt className="text-[12px] leading-[18px] font-semibold text-text">HTTP</dt>
                  <dd className="mt-1 text-[13px] leading-[20px] text-text-2">
                    {bi(locale, 'Requests each site once on this server without changing its content or settings.', 'يطلب كل موقع مرة واحدة على هذا الخادم دون تعديل محتواه أو إعداداته.')}
                  </dd>
                </div>
                <div>
                  <dt className="text-[12px] leading-[18px] font-semibold text-text">SSL</dt>
                  <dd className="mt-1 text-[13px] leading-[20px] text-text-2">
                    {bi(locale, 'Checks saved certificate coverage and expiry warning threshold (14 days).', 'يتحقق من تغطية الشهادة المحفوظة وتاريخ انتهائها (تحذير قبل 14 يوماً).')}
                  </dd>
                </div>
                <div>
                  <dt className="text-[12px] leading-[18px] font-semibold text-text">PHP</dt>
                  <dd className="mt-1 text-[13px] leading-[20px] text-text-2">
                    {bi(locale, 'Checks that the saved PHP version of each site is installed on this server.', 'يتحقق من أن إصدار PHP المحفوظ لكل موقع مثبّت على هذا الخادم.')}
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
