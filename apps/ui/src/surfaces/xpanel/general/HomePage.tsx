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
import { Form } from '../../../components/Form.tsx'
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
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { submitCrossPanelHandoff } from '../../login/HandoffLanding.tsx'
import { PluginAnchor, usePluginLinks } from '../../PluginLinks.tsx'
import {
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
import './messages.ts'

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
  const plugins = usePluginLinks() ?? []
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
        label: translate(locale, 'xpanelGeneral.common.diskSpace'),
        value: typeof diskUsed === 'number' ? formatBytes(diskUsed, locale) : t('common.unavailable'),
        helper: (
          <span className="tabular-nums">
            {translate(locale, 'xpanelGeneral.common.limit')}: {formatMibLimit(plan?.resources.diskMb, locale)}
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
        label: translate(locale, 'xpanelGeneral.common.monthlyBandwidth'),
        value: typeof bwUsed === 'number'
          ? formatBytes(bwUsed, locale)
          : translate(locale, 'xpanelGeneral.common.unmeasured'),
        helper: (
          <span className="tabular-nums">
            {translate(locale, 'xpanelGeneral.common.limit')}: {formatMibLimit(plan?.resources.bandwidthMbMonth, locale)}
          </span>
        ),
        badge: usage?.bandwidthMonth?.limited
          ? { tone: 'bad', label: translate(locale, 'xpanelGeneral.home.limited') }
          : typeof bwUsed === 'number'
            ? { tone: 'info', label: usage?.bandwidthMonth?.month ?? '—' }
            : { tone: 'neutral', label: translate(locale, 'common.pending') },
      },
      {
        id: 'domains',
        label: translate(locale, 'xpanelGeneral.home.sitesDomains'),
        value: data ? formatNumber(data.domains.length, locale) : '—',
        helper: (
          <span>
            {translate(locale, 'xpanelGeneral.home.addonCap')}: {formatLimitValue(plan?.caps.addonDomains, locale)}
          </span>
        ),
        badge: data?.account.primaryDomain
          ? { tone: data.account.status === 'active' ? 'ok' : 'warn', label: stateLabel(locale, data.account.status) }
          : undefined,
      },
      {
        id: 'mailboxes',
        label: translate(locale, 'xpanelGeneral.home.emailAccounts'),
        value: data ? formatNumber(mailboxes.length, locale) : '—',
        helper: (
          <span>
            {translate(locale, 'xpanelGeneral.common.cap')}: {formatLimitValue(plan?.caps.mailboxes, locale)}
          </span>
        ),
      },
    ]
  }, [data, diskLimitBytes, locale, mailboxes.length, t])

  const domainColumns = useMemo<DataTableColumn<DomainInfo>[]>(() => [
    {
      id: 'name',
      header: translate(locale, 'xpanelGeneral.common.domain'),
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
                  ? translate(locale, 'xpanelGeneral.home.primary')
                  : row.kind === 'addon'
                    ? translate(locale, 'xpanelGeneral.home.addon')
                    : row.kind === 'alias'
                      ? translate(locale, 'xpanelGeneral.home.alias')
                      : translate(locale, 'xpanelGeneral.home.subdomain')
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
      header: translate(locale, 'xpanelGeneral.home.sslStatus'),
      mobileRole: 'metric',
      cell: row => {
        const cert = data?.certificates.find(c => c.id === row.certificateId)
        if (row.suspended) {
          return <StatusBadge tone="warn" label={translate(locale, 'xpanelGeneral.common.suspended')} />
        }
        if (cert) {
          const expiry = Date.parse(cert.notAfter)
          if (!Number.isFinite(expiry)) return <StatusBadge tone="neutral" label={t('common.unknown')} />
          const expired = expiry <= Date.now()
          return (
            <StatusBadge
              tone={expired ? 'bad' : 'ok'}
              label={expired ? translate(locale, 'xpanelGeneral.home.expiredSsl') : translate(locale, 'xpanelGeneral.home.sslActive')}
            />
          )
        }
        return <StatusBadge tone="neutral" label={translate(locale, 'xpanelGeneral.home.noCertificate')} />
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
            {translate(locale, 'xpanelGeneral.home.manage')}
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
        title: translate(locale, 'xpanelGeneral.home.announcementDismissed'),
        tone: 'ok',
      })
    } catch (err) {
      const parsed = extractErrorMessage(err, locale)
      pushToast({
        title: translate(locale, 'xpanelGeneral.home.couldNotDismissAnnouncement'),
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
        title: translate(locale, 'xpanelGeneral.home.webmailSigninFailed'),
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
      setDomainError(translate(locale, 'xpanelGeneral.home.enterDomainName'))
      return
    }
    if (domainKind === 'subdomain' && !parentDomainId) {
      setDomainError(translate(locale, 'xpanelGeneral.home.selectParentDomain'))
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
        title: translate(locale, 'xpanelGeneral.home.domainAdded'),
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
    { to: '/files/manager', icon: <FolderOpen className="size-4 text-accent" aria-hidden="true" />, label: translate(locale, 'xpanelGeneral.common.fileManager') },
    { to: '/email/accounts', icon: <Mail className="size-4 text-accent" aria-hidden="true" />, label: translate(locale, 'xpanelGeneral.home.emailAccounts') },
    { to: '/databases/mariadb', icon: <Database className="size-4 text-accent" aria-hidden="true" />, label: translate(locale, 'xpanelGeneral.home.mariadbDatabases') },
    { to: '/domains', icon: <Globe className="size-4 text-accent" aria-hidden="true" />, label: translate(locale, 'xpanelGeneral.home.domains') },
    { to: '/security/ssl', icon: <Lock className="size-4 text-accent" aria-hidden="true" />, label: 'SSL/TLS' },
    { to: '/resources', icon: <HardDrive className="size-4 text-accent" aria-hidden="true" />, label: translate(locale, 'xpanelGeneral.home.resourcesQuotas') },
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
          label: translate(locale, 'xpanelGeneral.home.addDomain'),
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
            label: translate(locale, 'xpanelGeneral.home.viewResources'),
            icon: <Activity className="size-4" aria-hidden="true" />,
            onSelect: () => navigate('/resources'),
          },
          {
            id: 'site-health',
            label: translate(locale, 'xpanelGeneral.home.checkSiteHealth'),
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
              <CardHeader title={translate(locale, 'xpanelGeneral.home.plugins')} />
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
            <section aria-label={translate(locale, 'xpanelGeneral.home.announcements')} className="space-y-3">
              {data.announcements.map((item) => (
                <Card key={item.id} className="border-info-line bg-info-soft">
                  <div className="flex items-start justify-between gap-4">
                    <div className="min-w-0 space-y-1">
                      <div className="flex flex-wrap items-center gap-2">
                        <StatusBadge
                          tone={item.severity === 'warning' ? 'warn' : item.severity === 'maintenance' ? 'info' : 'neutral'}
                          label={
                            item.severity === 'warning'
                              ? translate(locale, 'xpanelGeneral.home.warning')
                              : item.severity === 'maintenance'
                                ? translate(locale, 'xpanelGeneral.home.maintenance')
                                : translate(locale, 'xpanelGeneral.home.info')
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
                      aria-label={translate(locale, 'xpanelGeneral.home.dismissAnnouncement')}
                    >
                      <X className="size-4" aria-hidden="true" />
                    </Button>
                  </div>
                </Card>
              ))}
            </section>
          )}

          {/* Rows of paired cards, then full-width cards, so the columns of the grid end together. */}
          <div className="grid grid-cols-1 lg:grid-cols-12 gap-4 lg:gap-6 items-start">
            {domainsVisible && <div className={quickLinks.length > 0 ? 'lg:col-span-8 min-w-0' : 'lg:col-span-12 min-w-0'}><DataTable
              rows={data.domains}
              columns={domainColumns}
              getRowId={row => row.id}
              getRowLabel={row => row.name}
              searchable={data.domains.length > 1}
              scrollRegionLabel={translate(locale, 'xpanelGeneral.home.sitesDomains')}
              searchPlaceholder={translate(locale, 'xpanelGeneral.home.filterDomains')}
              searchMatcher={(row, q) => row.name.toLowerCase().includes(q) || row.docRoot.toLowerCase().includes(q)}
              pageSize={10}
              toolbarExtra={
                <Link to="/domains" className="ds-btn ds-btn--secondary ds-btn--sm">
                  {translate(locale, 'xpanelGeneral.home.allDomains')}
                </Link>
              }
              emptyTitle={translate(locale, 'xpanelGeneral.home.noDomainsConfigured')}
              emptyDescription={translate(locale, 'xpanelGeneral.home.addDomainStartHostingFiles')}
            /></div>}

            {quickLinks.length > 0 && <Card className={domainsVisible ? 'lg:col-span-4 min-w-0' : 'lg:col-span-12 min-w-0'}>
              <CardHeader title={translate(locale, 'xpanelGeneral.home.quickActions')} />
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

            <Card className={mailVisible ? 'lg:col-span-8 min-w-0' : 'lg:col-span-12 min-w-0'}>
              <CardHeader
                title={translate(locale, 'xpanelGeneral.home.resourceQuotas')}
                subtitle={data.plan.name}
                actions={resourcesVisible && (
                  <Link to="/resources" className="ds-btn ds-btn--ghost ds-btn--sm">
                    {translate(locale, 'common.details')}
                  </Link>
                )}
              />
              <CardBody className="grid grid-cols-1 sm:grid-cols-2 gap-4">
                <QuotaMeter
                  label={translate(locale, 'xpanelGeneral.common.diskSpace')}
                  usedLabel={typeof data.usage?.diskBytes === 'number' ? formatBytes(data.usage.diskBytes, locale) : t('common.unavailable')}
                  limitLabel={formatMibLimit(data.plan.resources.diskMb, locale)}
                  percent={computeQuotaPercent(data.usage?.diskBytes, diskLimitBytes)}
                  locale={locale}
                />
                <QuotaMeter
                  label={translate(locale, 'xpanelGeneral.common.memory')}
                  usedLabel={typeof data.usage?.memoryBytes === 'number' ? formatBytes(data.usage.memoryBytes, locale) : t('common.unavailable')}
                  limitLabel={formatMibLimit(data.plan.resources.memoryMb, locale)}
                  percent={computeQuotaPercent(data.usage?.memoryBytes, memoryLimitBytes)}
                  locale={locale}
                />
                <QuotaMeter
                  label={translate(locale, 'xpanelGeneral.common.monthlyBandwidth')}
                  usedLabel={typeof data.usage?.bandwidthMonth?.totalBytes === 'number' ? formatBytes(data.usage.bandwidthMonth.totalBytes, locale) : translate(locale, 'xpanelGeneral.common.unmeasured')}
                  limitLabel={formatMibLimit(data.plan.resources.bandwidthMbMonth, locale)}
                  percent={computeQuotaPercent(data.usage?.bandwidthMonth?.totalBytes, bandwidthLimitBytes)}
                  locale={locale}
                />
                <QuotaMeter
                  label={translate(locale, 'xpanelGeneral.common.addonDomains')}
                  usedLabel={formatNumber(addonDomainCount, locale)}
                  limitLabel={formatLimitValue(data.plan.caps.addonDomains, locale)}
                  percent={computeQuotaPercent(addonDomainCount, data.plan.caps.addonDomains)}
                  locale={locale}
                />
                <QuotaMeter
                  label={translate(locale, 'xpanelGeneral.common.mailboxes')}
                  usedLabel={formatNumber(mailboxes.length, locale)}
                  limitLabel={formatLimitValue(data.plan.caps.mailboxes, locale)}
                  percent={computeQuotaPercent(mailboxes.length, data.plan.caps.mailboxes)}
                  locale={locale}
                />
                <QuotaMeter
                  label={translate(locale, 'xpanelGeneral.home.databases')}
                  usedLabel={formatNumber(activeDatabases.length, locale)}
                  limitLabel={formatLimitValue(data.plan.caps.databases, locale)}
                  percent={computeQuotaPercent(activeDatabases.length, data.plan.caps.databases)}
                  locale={locale}
                />
              </CardBody>
            </Card>

            {mailVisible && <Card className="lg:col-span-4 min-w-0">
              <CardHeader
                title={translate(locale, 'xpanelGeneral.home.webmailHandoff')}
                subtitle={translate(locale, 'xpanelGeneral.home.openMailboxDirectlyXmailWithout')}
              />
              <CardBody className="space-y-4">
                {mailboxes.length === 0 ? (
                  <EmptyState
                    title={translate(locale, 'xpanelGeneral.home.noMailboxesYet')}
                    description={translate(locale, 'xpanelGeneral.home.createEmailAccountFirstOpen')}
                    action={
                      <Link to="/email/accounts" className="ds-btn ds-btn--secondary ds-btn--sm">
                        {translate(locale, 'xpanelGeneral.home.emailAccounts')}
                      </Link>
                    }
                  />
                ) : (
                  <>
                    <Field label={translate(locale, 'xpanelGeneral.home.mailbox')}>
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
                    <Field label={translate(locale, 'xpanelGeneral.home.destination')}>
                      {({ id }) => (
                        <Select
                          id={id}
                          value={handoffLanding}
                          disabled={handoffPending}
                          onValueChange={val => setHandoffLanding(val as 'home' | 'calendar' | 'contacts')}
                          options={[
                            { value: 'home', label: translate(locale, 'xpanelGeneral.home.inbox') },
                            { value: 'calendar', label: translate(locale, 'xpanelGeneral.home.calendar') },
                            { value: 'contacts', label: translate(locale, 'xpanelGeneral.home.contacts') },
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
                      {translate(locale, 'xpanelGeneral.home.openXmail')}
                    </Button>
                  </>
                )}
              </CardBody>
            </Card>}

            <Card className="lg:col-span-12 min-w-0">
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
                <dl className="grid grid-cols-2 sm:grid-cols-3 gap-3">
                  <div>
                    <dt className="text-[12px] leading-[18px] text-muted">{translate(locale, 'xpanelGeneral.home.lastRun')}</dt>
                    <dd className="mt-0.5 text-[14px] leading-[22px] text-text tabular-nums">
                      {data.autoSsl?.lastRunAt ? <Bdi>{formatDateTime(data.autoSsl.lastRunAt, locale)}</Bdi> : '—'}
                    </dd>
                  </div>
                  <div>
                    <dt className="text-[12px] leading-[18px] text-muted">{translate(locale, 'xpanelGeneral.home.nextScheduledRun')}</dt>
                    <dd className="mt-0.5 text-[14px] leading-[22px] text-text tabular-nums">
                      {data.autoSsl?.nextRunAt ? <Bdi>{formatDateTime(data.autoSsl.nextRunAt, locale)}</Bdi> : '—'}
                    </dd>
                  </div>
                  {data.autoSsl?.renewDays !== null && data.autoSsl?.renewDays !== undefined && (
                    <div className="col-span-2 sm:col-span-1">
                      <dt className="text-[12px] leading-[18px] text-muted">{translate(locale, 'xpanelGeneral.home.renewalWindow')}</dt>
                      <dd className="mt-0.5 text-[14px] leading-[22px] text-text tabular-nums">
                        {formatNumber(data.autoSsl.renewDays, locale)} {translate(locale, 'xpanelGeneral.home.daysBeforeExpiry')}
                      </dd>
                    </div>
                  )}
                </dl>
              </CardBody>
            </Card>

            <Card className="lg:col-span-12 min-w-0">
              <CardHeader
                title={translate(locale, 'xpanelGeneral.home.recentActivity')}
                subtitle={
                  data.lastSignInAt
                    ? (
                      <span>
                        {translate(locale, 'xpanelGeneral.home.previousSignin')}: <Bdi>{formatDateTime(data.lastSignInAt, locale)}</Bdi>
                      </span>
                    )
                    : undefined
                }
              />
              <CardBody>
                {data.recentAudit.length === 0 ? (
                  <EmptyState
                    title={translate(locale, 'xpanelGeneral.home.noRecentEvents')}
                    description={translate(locale, 'xpanelGeneral.home.accountChangesSigninEventsAppear')}
                  />
                ) : (
                  <ul className="divide-y divide-line p-0 list-none">
                    {data.recentAudit.map((entry, index) => (
                      <li key={`${entry.at}-${entry.action}-${index}`} className="grid grid-cols-[minmax(0,1fr)_auto] items-center gap-4 py-3 first:pt-0 last:pb-0">
                        <div className="min-w-0 space-y-1 wrap-anywhere md:grid md:grid-cols-[minmax(0,1fr)_minmax(0,1fr)_auto] md:items-center md:gap-4 md:space-y-0">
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
        </>
      ) : null}

      <Drawer
        open={addDomainOpen && canCreateDomain}
        onOpenChange={(open) => {
          if (!domainSaving) setAddDomainOpen(open)
        }}
        title={translate(locale, 'xpanelGeneral.home.addDomain')}
        description={translate(locale, 'xpanelGeneral.home.createAddonDomainSubdomainUnder')}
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
              {translate(locale, 'xpanelGeneral.home.createDomain')}
            </Button>
          </>
        }
      >
        <Form id="add-domain-form" className="ds-form" onSubmit={(e) => { void handleCreateDomain(e) }}>
          <Field label={translate(locale, 'xpanelGeneral.home.domainType')} required>
            {({ id }) => (
              <Select
                id={id}
                value={domainKind}
                onValueChange={val => setDomainKind(val as 'addon' | 'subdomain')}
                disabled={domainSaving}
                options={[
                  { value: 'addon', label: translate(locale, 'xpanelGeneral.home.addonDomain') },
                  { value: 'subdomain', label: translate(locale, 'xpanelGeneral.home.subdomainLabel') },
                ]}
              />
            )}
          </Field>

          {domainKind === 'subdomain' && (
            <Field label={translate(locale, 'xpanelGeneral.home.parentDomain')} required>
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
            label={translate(locale, 'xpanelGeneral.home.domainName')}
            required
            hint={domainKind === 'subdomain' ? translate(locale, 'xpanelGeneral.home.enterFullSubdomainEG') : translate(locale, 'xpanelGeneral.home.exampleExampleCom')}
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

          <Field label={translate(locale, 'xpanelGeneral.home.siteRuntime')}>
            {({ id }) => (
              <Select
                id={id}
                value={siteType}
                onValueChange={val => setSiteType(val as 'php' | 'static')}
                disabled={domainSaving}
                options={[
                  { value: 'php', label: 'PHP' },
                  { value: 'static', label: translate(locale, 'xpanelGeneral.home.staticFiles') },
                ]}
              />
            )}
          </Field>

          {domainError && <ErrorState message={domainError} />}
        </Form>
      </Drawer>
    </div>
  )
}

export default HomePage
