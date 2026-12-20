import {
  Activity,
  ArrowUpRight,
  Database,
  FolderOpen,
  Globe,
  HardDrive,
  Lock,
  Mail,
  Plus,
  RefreshCw,
  ShieldCheck,
  X,
} from 'lucide-react'
import { useMemo, useState } from 'react'
import { Link, useNavigate } from 'react-router'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Card, CardBody, CardHeader } from '../../../components/Card.tsx'
import { DataTable, type DataTableColumn } from '../../../components/DataTable.tsx'
import { Drawer } from '../../../components/Drawer.tsx'
import { EmptyState } from '../../../components/EmptyState.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Field } from '../../../components/Field.tsx'
import { Input } from '../../../components/Input.tsx'
import { LiveReadState } from '../../../components/LiveReadState.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { Select } from '../../../components/Select.tsx'
import { Skeleton, TableSkeleton } from '../../../components/Skeleton.tsx'
import { StatStrip, type StatItem } from '../../../components/StatStrip.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { useAuth } from '../../../lib/auth-context.tsx'
import { findRouteMatch } from '../../manifests.ts'
import { apiGet, apiPost } from '../../../lib/api-client.ts'
import { formatBytes, formatDateTime, formatNumber } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { submitCrossPanelHandoff } from '../../login/HandoffLanding.tsx'
import { PluginAnchor, usePluginLinks } from '../../PluginLinks.tsx'
import {
  bi,
  buildBreadcrumbs,
  computeQuotaPercent,
  extractErrorMessage,
  formatLimitValue,
  formatMibLimit,
  QuotaMeter,
  type AccountAnnouncement,
  type AccountHomePayload,
  type DomainInfo,
  type WorkspacePageProps,
} from './shared.tsx'
import { stateLabel } from '../../../lib/state-labels.ts'

interface DomainWorkspaceMeta {
  readonly revision: string
  readonly domains?: readonly DomainInfo[]
}

interface HandoffResponse {
  readonly action: string
  readonly token: string
  readonly expiresAt: string
  readonly audience: string
}

export function HomePage({ surface, section, page }: WorkspacePageProps) {
  const { locale, t, tPage, tSection } = useI18n()
  const { pushToast } = useToast()
  const navigate = useNavigate()
  const { me, canAccessPage } = useAuth()
  const allowed = (route: string) => {
    const target = findRouteMatch(surface, route)
    return !!target && canAccessPage(target.page)
  }
  const domainsVisible = allowed('/domains')
  const settingsVisible = allowed('/domains/site-settings')
  const mailVisible = allowed('/email/accounts')
  const resourcesVisible = allowed('/resources')
  const { data: snapshot, loading, stale, error: loadError, reload: loadHome } = useLiveResource((signal) =>
    apiGet<AccountHomePayload>('/api/account/home', { signal }),
  )
  const data = stale ? null : snapshot
  const plugins = usePluginLinks()
  const canCreateDomain = !!data && domainsVisible && !me?.disabledFeatures?.includes('create-domain')
  const error = stale ? { message: t('states.stale'), unknownOutcome: false }
    : loadError ? extractErrorMessage(loadError, locale) : null
  const [dismissingId, setDismissingId] = useState<string | null>(null)

  const [pickedMailbox, setSelectedMailbox] = useState('')
  const [handoffLanding, setHandoffLanding] = useState<'home' | 'calendar' | 'contacts'>('home')
  const [handoffPending, setHandoffPending] = useState(false)

  const [addDomainOpen, setAddDomainOpen] = useState(false)
  const [domainName, setDomainName] = useState('')
  const [domainKind, setDomainKind] = useState<'addon' | 'subdomain'>('addon')
  const [pickedParentDomainId, setParentDomainId] = useState('')
  const [siteType, setSiteType] = useState<'php' | 'static'>('php')
  const [domainSaving, setDomainSaving] = useState(false)
  const [domainError, setDomainError] = useState<string | null>(null)

  const pageTitle = tPage(surface, page.id, page.name)
  const sectionTitle = tSection(surface, section.id, section.name)
  const breadcrumbs = useMemo(
    () => buildBreadcrumbs(surface, sectionTitle, pageTitle, page.route),
    [surface, sectionTitle, pageTitle, page.route],
  )

  const mailboxes = useMemo(
    () => (data?.serviceUsers ?? []).filter(user => user.services.email),
    [data],
  )

  const selectedMailbox = mailboxes.some(user => user.login === pickedMailbox)
    ? pickedMailbox
    : (mailboxes[0]?.login ?? '')
  const primaryDomainId = (data?.domains.find(d => d.kind === 'primary') ?? data?.domains[0])?.id ?? ''
  const parentDomainId = pickedParentDomainId || primaryDomainId

  const nonAliasDomains = useMemo(
    () => (data?.domains ?? []).filter(d => d.kind !== 'alias'),
    [data],
  )

  const activeDatabases = useMemo(
    () => (data?.databases ?? []).filter(db => db.trashedAt === null),
    [data],
  )

  const addonDomainCount = useMemo(
    () => (data?.domains ?? []).filter(d => d.kind === 'addon').length,
    [data],
  )

  const diskLimitBytes = typeof data?.plan.resources.diskMb === 'number'
    ? data.plan.resources.diskMb * 1024 * 1024
    : undefined
  const bandwidthLimitBytes = typeof data?.plan.resources.bandwidthMbMonth === 'number'
    ? data.plan.resources.bandwidthMbMonth * 1024 * 1024
    : undefined
  const memoryLimitBytes = typeof data?.plan.resources.memoryMb === 'number'
    ? data.plan.resources.memoryMb * 1024 * 1024
    : undefined

  const stats = useMemo<StatItem[]>(() => {
    const usage = data?.usage
    const plan = data?.plan
    const diskUsed = usage?.diskBytes
    const bwUsed = usage?.bandwidthMonth?.totalBytes
    const diskPct = computeQuotaPercent(diskUsed, diskLimitBytes)

    return [
      {
        id: 'disk',
        label: bi(locale, 'Disk space', 'مساحة القرص'),
        value: typeof diskUsed === 'number' ? formatBytes(diskUsed, locale) : t('common.unavailable'),
        helper: (
          <span className="tabular-nums">
            {bi(locale, 'Limit', 'الحد')}: {formatMibLimit(plan?.resources.diskMb, locale)}
          </span>
        ),
        badge: diskPct !== null
          ? {
              tone: diskPct >= 90 ? 'bad' : diskPct >= 75 ? 'warn' : 'ok',
              label: `${formatNumber(diskPct, locale)}%`,
            }
          : { tone: 'neutral', label: t('states.unavailable') },
      },
      {
        id: 'bandwidth',
        label: bi(locale, 'Monthly bandwidth', 'نقل البيانات الشهري'),
        value: typeof bwUsed === 'number'
          ? formatBytes(bwUsed, locale)
          : bi(locale, 'Unmeasured', 'غير مقاس'),
        helper: (
          <span className="tabular-nums">
            {bi(locale, 'Limit', 'الحد')}: {formatMibLimit(plan?.resources.bandwidthMbMonth, locale)}
          </span>
        ),
        badge: usage?.bandwidthMonth?.limited
          ? { tone: 'bad', label: bi(locale, 'Limited', 'مقيّد') }
          : typeof bwUsed === 'number'
            ? { tone: 'info', label: usage?.bandwidthMonth?.month ?? '—' }
            : { tone: 'neutral', label: bi(locale, 'Pending', 'قيد الانتظار') },
      },
      {
        id: 'domains',
        label: bi(locale, 'Sites & domains', 'المواقع والنطاقات'),
        value: data ? formatNumber(data.domains.length, locale) : '—',
        helper: (
          <span>
            {bi(locale, 'Addon cap', 'حد النطاقات الإضافية')}: {formatLimitValue(plan?.caps.addonDomains, locale)}
          </span>
        ),
        badge: data?.account.primaryDomain
          ? { tone: data.account.status === 'active' ? 'ok' : 'warn', label: stateLabel(locale, data.account.status) }
          : undefined,
      },
      {
        id: 'mailboxes',
        label: bi(locale, 'Email accounts', 'حسابات البريد'),
        value: data ? formatNumber(mailboxes.length, locale) : '—',
        helper: (
          <span>
            {bi(locale, 'Cap', 'الحد')}: {formatLimitValue(plan?.caps.mailboxes, locale)}
          </span>
        ),
      },
    ]
  }, [data, diskLimitBytes, locale, mailboxes.length, t])

  const domainColumns = useMemo<DataTableColumn<DomainInfo>[]>(() => [
    {
      id: 'name',
      header: bi(locale, 'Domain', 'النطاق'),
      sortValue: row => row.name,
      mobileRole: 'primary',
      cell: row => (
        <div className="min-w-0 space-y-0.5">
          <div className="flex flex-wrap items-center gap-2">
            {settingsVisible ? <Link
              to={`/domains/site-settings?domain=${encodeURIComponent(row.name)}`}
              className="min-w-0 wrap-anywhere font-mono text-[14px] leading-(--ds-lh-14) font-semibold text-accent hover:underline"
            >
              <Bdi>{row.name}</Bdi>
            </Link> : <Bdi className="font-mono wrap-anywhere font-semibold">{row.name}</Bdi>}
            <StatusBadge
              tone={row.kind === 'primary' ? 'info' : 'neutral'}
              label={
                row.kind === 'primary'
                  ? bi(locale, 'Primary', 'رئيسي')
                  : row.kind === 'addon'
                    ? bi(locale, 'Addon', 'إضافي')
                    : row.kind === 'alias'
                      ? bi(locale, 'Alias', 'مستعار')
                      : bi(locale, 'Subdomain', 'فرعي')
              }
            />
          </div>
          <p className="text-[12px] leading-(--ds-lh-12) font-mono text-text-2 wrap-anywhere">
            <Bdi>{row.docRoot}</Bdi>
          </p>
        </div>
      ),
    },
    {
      id: 'php',
      header: 'PHP',
      sortValue: row => row.php.version,
      mobileRole: 'secondary',
      cell: row => (
        <span className="font-mono text-[13px] leading-[20px] text-text-2">
          <Bdi>{row.siteType === 'php' ? `PHP ${row.php.version} (${row.php.handler})` : row.siteType}</Bdi>
        </span>
      ),
    },
    {
      id: 'ssl',
      header: bi(locale, 'SSL / Status', 'الشهادة والحالة'),
      mobileRole: 'metric',
      cell: row => {
        const cert = data?.certificates.find(c => c.id === row.certificateId)
        if (row.suspended) {
          return <StatusBadge tone="warn" label={bi(locale, 'Suspended', 'معلّق')} />
        }
        if (cert) {
          const expiry = Date.parse(cert.notAfter)
          if (!Number.isFinite(expiry)) return <StatusBadge tone="neutral" label={t('common.unknown')} />
          const expired = expiry <= Date.now()
          return (
            <StatusBadge
              tone={expired ? 'bad' : 'ok'}
              label={expired ? bi(locale, 'Expired SSL', 'شهادة منتهية') : bi(locale, 'SSL active', 'SSL مفعّل')}
            />
          )
        }
        return <StatusBadge tone="neutral" label={bi(locale, 'No certificate', 'بدون شهادة')} />
      },
    },
    ...(settingsVisible ? [{
      id: 'actions',
      header: t('common.actions'),
      align: 'end' as const,
      mobileRole: 'actions' as const,
      cell: (row: DomainInfo) => (
        <div className="inline-flex items-center gap-2">
          <Link
            to={`/domains/site-settings?domain=${encodeURIComponent(row.name)}`}
            className="ds-btn ds-btn--secondary ds-btn--sm"
          >
            {bi(locale, 'Manage', 'إدارة')}
          </Link>
        </div>
      ),
    }] : []),
  ], [data?.certificates, locale, t, settingsVisible])

  const handleDismissAnnouncement = async (announcement: AccountAnnouncement) => {
    setDismissingId(announcement.id)
    try {
      await apiPost(`/api/account/announcements/${encodeURIComponent(announcement.id)}/dismiss`)
      await loadHome()
      pushToast({
        title: bi(locale, 'Announcement dismissed', 'تم إخفاء الإعلان'),
        tone: 'ok',
      })
    } catch (err) {
      const parsed = extractErrorMessage(err, locale)
      pushToast({
        title: bi(locale, 'Could not dismiss announcement', 'تعذر إخفاء الإعلان'),
        description: parsed.message,
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
      })
    } finally {
      setDismissingId(null)
    }
  }

  const handleOpenWebmail = async () => {
    if (!mailVisible || !selectedMailbox || handoffPending) return
    setHandoffPending(true)
    try {
      const res = await apiPost<HandoffResponse>('/api/handoff/xmail', {
        mailbox: selectedMailbox,
        landing: handoffLanding,
      })
      submitCrossPanelHandoff(res.action, res.token)
    } catch (err) {
      const parsed = extractErrorMessage(err, locale)
      pushToast({
        title: bi(locale, 'Webmail sign-in failed', 'تعذر فتح البريد'),
        description: parsed.message,
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
      })
      setHandoffPending(false)
    }
  }

  const handleCreateDomain = async (event: React.FormEvent) => {
    event.preventDefault()
    if (!canCreateDomain || domainSaving) return
    const trimmed = domainName.trim().toLowerCase()
    if (!trimmed) {
      setDomainError(bi(locale, 'Enter a domain name.', 'أدخل اسم النطاق.'))
      return
    }
    if (domainKind === 'subdomain' && !parentDomainId) {
      setDomainError(bi(locale, 'Select a parent domain.', 'اختر النطاق الأب.'))
      return
    }

    setDomainSaving(true)
    setDomainError(null)
    try {
      const workspace = await apiGet<DomainWorkspaceMeta>('/api/domains')
      await apiPost('/api/domains', {
        name: trimmed,
        kind: domainKind,
        ...(domainKind === 'subdomain' ? { parentId: parentDomainId } : {}),
        siteType,
        expectedRevision: workspace.revision,
      })
      pushToast({
        title: bi(locale, 'Domain added', 'تمت إضافة النطاق'),
        description: trimmed,
        tone: 'ok',
      })
      setDomainName('')
      setAddDomainOpen(false)
      await loadHome()
    } catch (err) {
      const parsed = extractErrorMessage(err, locale)
      setDomainError(parsed.message)
    } finally {
      setDomainSaving(false)
    }
  }

  const quickLinks = useMemo(() => [
    { to: '/files/manager', icon: <FolderOpen className="size-4 text-accent" aria-hidden="true" />, label: bi(locale, 'File manager', 'مدير الملفات') },
    { to: '/email/accounts', icon: <Mail className="size-4 text-accent" aria-hidden="true" />, label: bi(locale, 'Email accounts', 'حسابات البريد') },
    { to: '/databases/mariadb', icon: <Database className="size-4 text-accent" aria-hidden="true" />, label: bi(locale, 'MariaDB databases', 'قواعد البيانات') },
    { to: '/domains', icon: <Globe className="size-4 text-accent" aria-hidden="true" />, label: bi(locale, 'Domains', 'النطاقات') },
    { to: '/security/ssl', icon: <Lock className="size-4 text-accent" aria-hidden="true" />, label: 'SSL/TLS' },
    { to: '/resources', icon: <HardDrive className="size-4 text-accent" aria-hidden="true" />, label: bi(locale, 'Resources & quotas', 'الموارد والحصص') },
  ].filter(item => {
    const target = findRouteMatch(surface, item.to)
    return target && canAccessPage(target.page)
  }), [locale, surface, canAccessPage])

  const headerStatus = data
    ? <LiveReadState state={data.usage ? 'verified' : 'host-gated'} />
    : error
      ? <LiveReadState state="unavailable" />
      : undefined

  return (
    <div className="space-y-4 sm:space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={headerStatus}
        primaryAction={canCreateDomain ? {
          label: bi(locale, 'Add domain', 'إضافة نطاق'),
          icon: <Plus className="size-4" aria-hidden="true" />,
          onClick: () => {
            setDomainError(null)
            setAddDomainOpen(true)
          },
        } : undefined}
        secondaryActions={[
          {
            id: 'refresh',
            label: t('common.refresh'),
            icon: <RefreshCw className="size-4" aria-hidden="true" />,
            onSelect: () => { void loadHome() },
          },
          {
            id: 'resources',
            label: bi(locale, 'View resources', 'عرض الموارد'),
            icon: <Activity className="size-4" aria-hidden="true" />,
            onSelect: () => navigate('/resources'),
          },
          {
            id: 'site-health',
            label: bi(locale, 'Check site health', 'فحص صحة المواقع'),
            icon: <ShieldCheck className="size-4" aria-hidden="true" />,
            onSelect: () => navigate('/health'),
          },
        ].filter(item => item.id === 'refresh' || (item.id === 'resources' ? resourcesVisible : allowed('/health')))}
      />

      {loading && !data ? (
        <div className="space-y-6" aria-busy="true">
          <div className="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-4 gap-4">
            <Skeleton heightClass="h-28" />
            <Skeleton heightClass="h-28" />
            <Skeleton heightClass="h-28" />
            <Skeleton heightClass="h-28" />
          </div>
          <TableSkeleton rows={4} columns={4} />
        </div>
      ) : error && !data ? (
        <ErrorState
          message={error.message}
          unknownOutcome={error.unknownOutcome}
          onRetry={loadHome}
        />
      ) : data ? (
        <>
          <div data-ds-dashboard="true">
            <StatStrip items={stats} />
          </div>

          {plugins.length > 0 && (
            <Card>
              <CardHeader title={bi(locale, 'Plugins', 'الإضافات')} />
              <CardBody>
                <ul className="flex flex-wrap gap-x-6 gap-y-2">
                  {plugins.map(link => (
                    <li key={`${link.plugin}/${link.id}`}>
                      <PluginAnchor link={link} className="inline-flex min-h-10 items-center gap-2 font-medium text-accent" />
                    </li>
                  ))}
                </ul>
              </CardBody>
            </Card>
          )}

          {data.announcements.length > 0 && (
            <section aria-label={bi(locale, 'Announcements', 'الإعلانات')} className="space-y-3">
              {data.announcements.map((item) => (
                <Card key={item.id} className="border-info-line bg-info-soft">
                  <div className="flex items-start justify-between gap-4">
                    <div className="min-w-0 space-y-1">
                      <div className="flex flex-wrap items-center gap-2">
                        <StatusBadge
                          tone={item.severity === 'warning' ? 'warn' : item.severity === 'maintenance' ? 'info' : 'neutral'}
                          label={
                            item.severity === 'warning'
                              ? bi(locale, 'Warning', 'تنبيه')
                              : item.severity === 'maintenance'
                                ? bi(locale, 'Maintenance', 'صيانة')
                                : bi(locale, 'Info', 'معلومة')
                          }
                        />
                        <h2 className="text-[16px] leading-[24px] font-semibold text-text">
                          {locale === 'ar' ? item.title.ar : item.title.en}
                        </h2>
                      </div>
                      <p className="text-[14px] leading-[22px] text-text-2 whitespace-pre-line">
                        {locale === 'ar' ? item.body.ar : item.body.en}
                      </p>
                    </div>
                    <Button
                      variant="ghost"
                      size="sm"
                      iconOnly
                      disabled={dismissingId !== null}
                      loading={dismissingId === item.id}
                      onClick={() => { void handleDismissAnnouncement(item) }}
                      aria-label={bi(locale, 'Dismiss announcement', 'إخفاء الإعلان')}
                    >
                      <X className="size-4" aria-hidden="true" />
                    </Button>
                  </div>
                </Card>
              ))}
            </section>
          )}

          <div className="grid grid-cols-1 lg:grid-cols-12 gap-4 lg:gap-6 items-start">
            <div className="lg:col-span-8 space-y-4 lg:space-y-6 min-w-0">
              {domainsVisible && <DataTable
                rows={data.domains}
                columns={domainColumns}
                getRowId={row => row.id}
                getRowLabel={row => row.name}
                searchable={data.domains.length > 1}
                scrollRegionLabel={bi(locale, 'Sites & domains', 'المواقع والنطاقات')}
                searchPlaceholder={bi(locale, 'Filter domains...', 'تصفية النطاقات...')}
                searchMatcher={(row, q) => row.name.toLowerCase().includes(q) || row.docRoot.toLowerCase().includes(q)}
                pageSize={10}
                toolbarExtra={
                  <Link to="/domains" className="ds-btn ds-btn--secondary ds-btn--sm">
                    {bi(locale, 'All domains', 'كل النطاقات')}
                  </Link>
                }
                emptyTitle={bi(locale, 'No domains configured', 'لا توجد نطاقات مضافة')}
                emptyDescription={bi(locale, 'Add a domain to start hosting files and mail.', 'أضف نطاقاً لبدء استضافة الملفات والبريد.')}
              />}

              <Card>
                <CardHeader
                  title={bi(locale, 'Recent activity', 'النشاط الأخير')}
                  subtitle={
                    data.lastSignInAt
                      ? (
                        <span>
                          {bi(locale, 'Previous sign-in', 'آخر تسجيل دخول')}: <Bdi>{formatDateTime(data.lastSignInAt, locale)}</Bdi>
                        </span>
                      )
                      : undefined
                  }
                />
                <CardBody>
                  {data.recentAudit.length === 0 ? (
                    <EmptyState
                      title={bi(locale, 'No recent events', 'لا توجد أحداث حديثة')}
                      description={bi(locale, 'Account changes and sign-in events will appear here.', 'ستظهر تغييرات الحساب وأحداث الدخول هنا.')}
                    />
                  ) : (
                    <ul className="divide-y divide-line p-0 list-none">
                      {data.recentAudit.map((entry, index) => (
                        <li key={`${entry.at}-${entry.action}-${index}`} className="grid grid-cols-[minmax(0,1fr)_auto] items-center gap-4 py-3 first:pt-0 last:pb-0">
                          <div className="min-w-0 space-y-1 wrap-anywhere">
                            <p className="text-[14px] leading-[22px] font-medium text-text">
                              <Bdi>{entry.action}</Bdi>
                            </p>
                            <p className="text-[12px] leading-(--ds-lh-12) text-text-2">
                              <Bdi>{entry.actor}</Bdi> · <Bdi>{entry.target}</Bdi>
                            </p>
                            <time dateTime={entry.at} className="block text-[12px] leading-(--ds-lh-12) text-muted tabular-nums">
                              <Bdi>{formatDateTime(entry.at, locale)}</Bdi>
                            </time>
                          </div>
                          <div>
                            <StatusBadge
                              tone={entry.outcome === 'ok' ? 'ok' : entry.outcome === 'denied' ? 'warn' : 'bad'}
                              label={stateLabel(locale, entry.outcome)}
                            />
                          </div>
                        </li>
                      ))}
                    </ul>
                  )}
                </CardBody>
              </Card>
            </div>

            <div className="lg:col-span-4 space-y-4 lg:space-y-6 min-w-0">
              <Card>
                <CardHeader
                  title={bi(locale, 'Resource quotas', 'حصص الموارد')}
                  subtitle={data.plan.name}
                  actions={resourcesVisible && (
                    <Link to="/resources" className="ds-btn ds-btn--ghost ds-btn--sm">
                      {bi(locale, 'Details', 'التفاصيل')}
                    </Link>
                  )}
                />
                <CardBody className="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-1 gap-4">
                  <QuotaMeter
                    label={bi(locale, 'Disk space', 'مساحة القرص')}
                    usedLabel={typeof data.usage?.diskBytes === 'number' ? formatBytes(data.usage.diskBytes, locale) : t('common.unavailable')}
                    limitLabel={formatMibLimit(data.plan.resources.diskMb, locale)}
                    percent={computeQuotaPercent(data.usage?.diskBytes, diskLimitBytes)}
                    locale={locale}
                  />
                  <QuotaMeter
                    label={bi(locale, 'Memory', 'الذاكرة')}
                    usedLabel={typeof data.usage?.memoryBytes === 'number' ? formatBytes(data.usage.memoryBytes, locale) : t('common.unavailable')}
                    limitLabel={formatMibLimit(data.plan.resources.memoryMb, locale)}
                    percent={computeQuotaPercent(data.usage?.memoryBytes, memoryLimitBytes)}
                    locale={locale}
                  />
                  <QuotaMeter
                    label={bi(locale, 'Monthly bandwidth', 'نقل البيانات الشهري')}
                    usedLabel={typeof data.usage?.bandwidthMonth?.totalBytes === 'number' ? formatBytes(data.usage.bandwidthMonth.totalBytes, locale) : bi(locale, 'Unmeasured', 'غير مقاس')}
                    limitLabel={formatMibLimit(data.plan.resources.bandwidthMbMonth, locale)}
                    percent={computeQuotaPercent(data.usage?.bandwidthMonth?.totalBytes, bandwidthLimitBytes)}
                    locale={locale}
                  />
                  <QuotaMeter
                    label={bi(locale, 'Addon domains', 'النطاقات الإضافية')}
                    usedLabel={formatNumber(addonDomainCount, locale)}
                    limitLabel={formatLimitValue(data.plan.caps.addonDomains, locale)}
                    percent={computeQuotaPercent(addonDomainCount, data.plan.caps.addonDomains)}
                    locale={locale}
                  />
                  <QuotaMeter
                    label={bi(locale, 'Mailboxes', 'صناديق البريد')}
                    usedLabel={formatNumber(mailboxes.length, locale)}
                    limitLabel={formatLimitValue(data.plan.caps.mailboxes, locale)}
                    percent={computeQuotaPercent(mailboxes.length, data.plan.caps.mailboxes)}
                    locale={locale}
                  />
                  <QuotaMeter
                    label={bi(locale, 'Databases', 'قواعد البيانات')}
                    usedLabel={formatNumber(activeDatabases.length, locale)}
                    limitLabel={formatLimitValue(data.plan.caps.databases, locale)}
                    percent={computeQuotaPercent(activeDatabases.length, data.plan.caps.databases)}
                    locale={locale}
                  />
                </CardBody>
              </Card>

              {quickLinks.length > 0 && <Card>
                <CardHeader title={bi(locale, 'Quick actions', 'إجراءات سريعة')} />
                <CardBody>
                  <div className="grid grid-cols-2 gap-2.5">
                    {quickLinks.map(item => (
                      <Link
                        key={item.to}
                        to={item.to}
                        className="flex items-center gap-2 min-h-[44px] rounded-control border border-line bg-subtle px-3 py-2 text-[13px] leading-[20px] font-medium text-text hover:border-line-strong hover:bg-surface no-underline transition-colors"
                      >
                        {item.icon}
                        <span className="min-w-0 wrap-anywhere">{item.label}</span>
                      </Link>
                    ))}
                  </div>
                </CardBody>
              </Card>}

              {mailVisible && <Card>
                <CardHeader
                  title={bi(locale, 'Webmail handoff', 'فتح البريد الإلكتروني (xMail)')}
                  subtitle={bi(locale, 'Open a mailbox directly in xMail without re-entering credentials.', 'افتح صندوق البريد مباشرة في xMail دون إعادة إدخال كلمة المرور.')}
                />
                <CardBody className="space-y-4">
                  {mailboxes.length === 0 ? (
                    <EmptyState
                      title={bi(locale, 'No mailboxes yet', 'لا توجد صناديق بريد')}
                      description={bi(locale, 'Create an email account first to open xMail.', 'أنشئ حساب بريد إلكتروني أولاً لفتح xMail.')}
                      action={
                        <Link to="/email/accounts" className="ds-btn ds-btn--secondary ds-btn--sm">
                          {bi(locale, 'Email accounts', 'حسابات البريد')}
                        </Link>
                      }
                    />
                  ) : (
                    <>
                      <Field label={bi(locale, 'Mailbox', 'صندوق البريد')}>
                        {({ id }) => (
                          <Select
                            id={id}
                            value={selectedMailbox}
                            onValueChange={setSelectedMailbox}
                            disabled={handoffPending}
                            options={mailboxes.map(user => ({ value: user.login, label: user.login, technical: true }))}
                          />
                        )}
                      </Field>
                      <Field label={bi(locale, 'Destination', 'الوجهة')}>
                        {({ id }) => (
                          <Select
                            id={id}
                            value={handoffLanding}
                            disabled={handoffPending}
                            onValueChange={val => setHandoffLanding(val as 'home' | 'calendar' | 'contacts')}
                            options={[
                              { value: 'home', label: bi(locale, 'Inbox', 'البريد الوارد') },
                              { value: 'calendar', label: bi(locale, 'Calendar', 'التقويم') },
                              { value: 'contacts', label: bi(locale, 'Contacts', 'جهات الاتصال') },
                            ]}
                          />
                        )}
                      </Field>
                      <Button
                        variant="primary"
                        className="w-full"
                        loading={handoffPending}
                        disabled={!selectedMailbox || handoffPending}
                        trailingIcon={<ArrowUpRight className="size-4" aria-hidden="true" />}
                        onClick={() => { void handleOpenWebmail() }}
                      >
                        {bi(locale, 'Open in xMail', 'فتح في xMail')}
                      </Button>
                    </>
                  )}
                </CardBody>
              </Card>}

              <Card>
                <CardHeader
                  title="AutoSSL"
                  actions={
                    <StatusBadge
                      tone={
                        data.autoSsl?.state === 'active'
                          ? 'ok'
                          : data.autoSsl?.state === 'disabled'
                            ? 'warn'
                            : 'neutral'
                      }
                      label={
                        data.autoSsl?.state === 'active'
                          ? t('common.active')
                          : data.autoSsl?.state === 'disabled'
                            ? t('common.disabled')
                            : t('common.unavailable')
                      }
                    />
                  }
                />
                <CardBody>
                  <dl className="grid grid-cols-2 gap-3 ">
                    <div>
                      <dt className="text-[12px] leading-[18px] text-muted">{bi(locale, 'Last run', 'آخر تشغيل')}</dt>
                      <dd className="mt-0.5 text-[14px] leading-[22px] text-text tabular-nums">
                        {data.autoSsl?.lastRunAt ? <Bdi>{formatDateTime(data.autoSsl.lastRunAt, locale)}</Bdi> : '—'}
                      </dd>
                    </div>
                    <div>
                      <dt className="text-[12px] leading-[18px] text-muted">{bi(locale, 'Next scheduled run', 'التشغيل المجدول التالي')}</dt>
                      <dd className="mt-0.5 text-[14px] leading-[22px] text-text tabular-nums">
                        {data.autoSsl?.nextRunAt ? <Bdi>{formatDateTime(data.autoSsl.nextRunAt, locale)}</Bdi> : '—'}
                      </dd>
                    </div>
                    {data.autoSsl?.renewDays !== null && data.autoSsl?.renewDays !== undefined && (
                      <div className="col-span-2">
                        <dt className="text-[12px] leading-[18px] text-muted">{bi(locale, 'Renewal window', 'نافذة التجديد')}</dt>
                        <dd className="mt-0.5 text-[14px] leading-[22px] text-text tabular-nums">
                          {formatNumber(data.autoSsl.renewDays, locale)} {bi(locale, 'days before expiry', 'يوم قبل الانتهاء')}
                        </dd>
                      </div>
                    )}
                  </dl>
                </CardBody>
              </Card>
            </div>
          </div>
        </>
      ) : null}

      <Drawer
        open={addDomainOpen && canCreateDomain}
        onOpenChange={(open) => {
          if (!domainSaving) setAddDomainOpen(open)
        }}
        title={bi(locale, 'Add domain', 'إضافة نطاق')}
        description={bi(locale, 'Create an addon domain or subdomain under this hosting account.', 'أنشئ نطاقاً إضافياً أو نطاقاً فرعياً ضمن حساب الاستضافة.')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setAddDomainOpen(false)} disabled={domainSaving}>
              {t('common.cancel')}
            </Button>
            <Button
              type="submit"
              form="add-domain-form"
              variant="primary"
              loading={domainSaving}
              disabled={domainSaving}
            >
              {bi(locale, 'Create domain', 'إنشاء النطاق')}
            </Button>
          </>
        }
      >
        <form id="add-domain-form" className="ds-form" onSubmit={(e) => { void handleCreateDomain(e) }} noValidate>
          <Field label={bi(locale, 'Domain type', 'نوع النطاق')} required>
            {({ id }) => (
              <Select
                id={id}
                value={domainKind}
                onValueChange={val => setDomainKind(val as 'addon' | 'subdomain')}
                disabled={domainSaving}
                options={[
                  { value: 'addon', label: bi(locale, 'Addon domain', 'نطاق إضافي') },
                  { value: 'subdomain', label: bi(locale, 'Subdomain', 'نطاق فرعي') },
                ]}
              />
            )}
          </Field>

          {domainKind === 'subdomain' && (
            <Field label={bi(locale, 'Parent domain', 'النطاق الأب')} required>
              {({ id }) => (
                <Select
                  id={id}
                  value={parentDomainId}
                  onValueChange={setParentDomainId}
                  disabled={domainSaving}
                  options={nonAliasDomains.map(d => ({ value: d.id, label: d.name, technical: true }))}
                />
              )}
            </Field>
          )}

          <Field
            label={bi(locale, 'Domain name', 'اسم النطاق')}
            required
            hint={domainKind === 'subdomain' ? bi(locale, 'Enter the full subdomain, e.g. blog.example.com.', 'أدخل النطاق الفرعي كاملاً مثل blog.example.com.') : bi(locale, 'Example: example.com', 'مثال: example.com')}
          >
            {({ id }) => (
              <Input
                id={id}
                value={domainName}
                onChange={e => setDomainName(e.target.value)}
                disabled={domainSaving}
                placeholder={domainKind === 'subdomain' ? 'app.example.com' : 'example.com'}
                technicalLtr
                autoFocus
              />
            )}
          </Field>

          <Field label={bi(locale, 'Site runtime', 'نوع الموقع')}>
            {({ id }) => (
              <Select
                id={id}
                value={siteType}
                onValueChange={val => setSiteType(val as 'php' | 'static')}
                disabled={domainSaving}
                options={[
                  { value: 'php', label: 'PHP' },
                  { value: 'static', label: bi(locale, 'Static files', 'ملفات ثابتة') },
                ]}
              />
            )}
          </Field>

          {domainError && <ErrorState message={domainError} />}
        </form>
      </Drawer>
    </div>
  )
}

export default HomePage
