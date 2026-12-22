import { Cloud, Link2, Plus, RefreshCw, Trash2 } from 'lucide-react'
import { useMemo, useState } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Card, CardBody, CardFooter, CardHeader } from '../../../components/Card.tsx'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { DataTable, type DataTableColumn } from '../../../components/DataTable.tsx'
import { Dialog } from '../../../components/Dialog.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Field } from '../../../components/Field.tsx'
import { Input } from '../../../components/Input.tsx'
import { LiveFormNotice } from '../../../components/LiveFormNotice.tsx'
import { LiveReadState } from '../../../components/LiveReadState.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { Select } from '../../../components/Select.tsx'
import { TableSkeleton } from '../../../components/Skeleton.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { Switch } from '../../../components/Switch.tsx'
import { Tabs, type TabItem } from '../../../components/Tabs.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { apiGet, apiPost, apiPut } from '../../../lib/api-client.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import {
  bi,
  buildBreadcrumbs,
  extractErrorMessage,
  formatTimestamp,
  type WorkspacePageProps,
} from './shared.tsx'
import { ProviderRecords } from './ProviderRecords.tsx'
import { stateLabel } from '../../../lib/state-labels.ts'

interface ProviderAccount {
  readonly id: string
  readonly provider: 'cloudflare'
  readonly label: string
  readonly tokenId: string
  readonly createdAt: string
  readonly verifiedAt: string
}

interface ProviderLink {
  readonly domain: string
  readonly accountId: string
  readonly zoneId: string
  readonly zoneName: string
  readonly linkedAt: string
}

interface ProvidersResponse {
  readonly revision: string
  readonly accounts: readonly ProviderAccount[]
  readonly links: readonly ProviderLink[]
  readonly domains: readonly string[]
}

interface ZoneComparisonRecord {
  readonly name: string
  readonly type: string
  readonly local: readonly string[]
  readonly cloudflare: readonly string[]
  readonly proxied: boolean | null
  readonly state: 'match' | 'differs' | 'missing_at_cloudflare' | 'only_at_cloudflare'
}

interface ZoneDetailResponse {
  readonly domain: string
  readonly zoneId: string
  readonly status: string
  readonly paused: boolean
  readonly nameServers: readonly string[]
  readonly sslMode: string
  readonly localZone: boolean
  readonly records: readonly ZoneComparisonRecord[]
  readonly truncated: boolean
  readonly observedAt: string
}

interface AutoDnsResponse {
  readonly revision: string
  readonly policy: {
    readonly enabled: boolean
    readonly ttl: number
    readonly proxied: boolean
  }
}

export default function DnsProvidersPage({ surface, section, page }: WorkspacePageProps) {
  const { locale, t, tPage, tSection } = useI18n()
  const { pushToast } = useToast()

  const pageTitle = tPage(surface, page.id, page.name)
  const sectionTitle = tSection(surface, section.id, section.name)
  const breadcrumbs = useMemo(
    () => buildBreadcrumbs(surface, sectionTitle, pageTitle, page.route),
    [surface, sectionTitle, pageTitle, page.route],
  )

  const [activeTab, setActiveTab] = useState('links')
  const providers = useLiveResource((signal) =>
    apiGet<ProvidersResponse>('/api/server/sec/dns-providers', { signal }),
  )
  const { data, loading, reload: loadProviders } = providers
  const error = providers.error ? extractErrorMessage(providers.error, locale) : null

  // Connect provider dialog
  const [connectOpen, setConnectOpenState] = useState(false)
  // Each dialog sends the providers revision it opened on: a concurrent change is refused, not overwritten.
  const [connectRevision, setConnectRevision] = useState('')
  const setConnectOpen = (open: boolean) => {
    if (open) setConnectRevision(data?.revision ?? '')
    setConnectOpenState(open)
  }
  const [label, setLabel] = useState('')
  const [token, setToken] = useState('')
  const [connecting, setConnecting] = useState(false)
  const [connectError, setConnectError] = useState<string | null>(null)

  // Link domain dialog
  const [linkOpen, setLinkOpenState] = useState(false)
  const [linkRevision, setLinkRevision] = useState('')
  const setLinkOpen = (open: boolean) => {
    if (open) setLinkRevision(data?.revision ?? '')
    setLinkOpenState(open)
  }
  const [linkDomainChoice, setLinkDomain] = useState('')
  const [linkAccountChoice, setLinkAccountId] = useState('')
  const linkAccountId = linkAccountChoice || data?.accounts[0]?.id || ''
  const linkDomain =
    linkDomainChoice || data?.domains.find(d => !data.links.some(l => l.domain === d)) || ''
  const [linking, setLinking] = useState(false)

  // Remove confirm dialogs
  const [removeAccount, setRemoveAccount] = useState<ProviderAccount | null>(null)
  const [unlinkDomain, setUnlinkDomain] = useState<ProviderLink | null>(null)

  // Zone inspect
  const [inspectDomainChoice, setInspectDomain] = useState('')
  const inspectDomain = inspectDomainChoice || data?.links[0]?.domain || ''
  const [zoneDetail, setZoneDetail] = useState<ZoneDetailResponse | null>(null)
  const [zoneLoading, setZoneLoading] = useState(false)

  // Auto-DNS settings
  // Loaded on first visit to the Auto-DNS tab, then kept live.
  const [autoDnsRequested, setAutoDnsRequested] = useState(false)
  const autoDnsResource = useLiveResource(
    async (signal) => {
      if (!autoDnsRequested) return null
      try {
        return await apiGet<AutoDnsResponse>('/api/server/sec/auto-dns', { signal })
      } catch (err) {
        if (!signal.aborted) {
          pushToast({ title: bi(locale, 'Auto-DNS unavailable', 'تعذر تحميل Auto-DNS'), description: extractErrorMessage(err, locale).message, tone: 'warn' })
        }
        throw err
      }
    },
    { deps: [autoDnsRequested] },
  )
  const autoDns = autoDnsResource.data ?? null
  const loadAutoDns = () => {
    if (autoDnsRequested) void autoDnsResource.reload()
    else setAutoDnsRequested(true)
  }
  const savedAutoDns = useMemo(
    () =>
      autoDns
        ? {
            enabled: autoDns.policy.enabled,
            ttl: String(autoDns.policy.ttl),
            proxied: autoDns.policy.proxied,
            revision: autoDns.revision,
          }
        : null,
    [autoDns],
  )
  const autoDnsForm = useLiveForm(savedAutoDns, { enabled: false, ttl: '3600', proxied: false, revision: '' })
  const { enabled: autoEnabled, ttl: autoTtl, proxied: autoProxied } = autoDnsForm.values
  const setAutoEnabled = (value: boolean) => autoDnsForm.set('enabled', value)
  const setAutoTtl = (value: string) => autoDnsForm.set('ttl', value)
  const setAutoProxied = (value: boolean) => autoDnsForm.set('proxied', value)
  const [savingAutoDns, setSavingAutoDns] = useState(false)

  const accountMap = useMemo(
    () => new Map((data?.accounts ?? []).map(a => [a.id, a.label])),
    [data],
  )

  const handleConnectProvider = async () => {
    if (!data || connecting) return
    setConnecting(true)
    setConnectError(null)
    try {
      await apiPost<ProvidersResponse>('/api/server/sec/dns-providers/accounts', {
        label: label.trim(),
        token: token.trim(),
        expectedRevision: connectRevision,
      })
      setConnectOpen(false)
      setLabel('')
      setToken('')
      pushToast({ title: bi(locale, 'Cloudflare account connected', 'تم ربط حساب Cloudflare'), tone: 'ok' })
      await loadProviders()
    } catch (err) {
      setConnectError(extractErrorMessage(err, locale).message)
    } finally {
      setConnecting(false)
    }
  }

  const handleLinkDomain = async () => {
    if (!data || linking || !linkDomain || !linkAccountId) return
    setLinking(true)
    try {
      await apiPost<ProvidersResponse>('/api/server/sec/dns-providers/links', {
        domain: linkDomain,
        accountId: linkAccountId,
        expectedRevision: linkRevision,
      })
      setLinkOpen(false)
      pushToast({ title: bi(locale, 'Domain linked to Cloudflare', 'تم ربط النطاق بـ Cloudflare'), description: linkDomain, tone: 'ok' })
      await loadProviders()
    } catch (err) {
      pushToast({ title: bi(locale, 'Link failed', 'فشل الربط'), description: extractErrorMessage(err, locale).message, tone: 'bad' })
    } finally {
      setLinking(false)
    }
  }

  const handleInspectZone = async (domainName: string) => {
    if (!domainName) return
    setInspectDomain(domainName)
    setActiveTab('inspect')
    setZoneLoading(true)
    try {
      const res = await apiGet<ZoneDetailResponse>(`/api/server/sec/dns-providers/zone?domain=${encodeURIComponent(domainName)}`)
      setZoneDetail(res)
    } catch (err) {
      pushToast({ title: domainName, description: extractErrorMessage(err, locale).message, tone: 'bad' })
      setZoneDetail(null)
    } finally {
      setZoneLoading(false)
    }
  }

  const handlePurgeCache = async (domainName: string) => {
    try {
      await apiPost('/api/server/sec/dns-providers/purge', { domain: domainName })
      pushToast({ title: bi(locale, 'Cloudflare cache purged', 'تم مسح ذاكرة التخزين المؤقت في Cloudflare'), description: domainName, tone: 'ok' })
    } catch (err) {
      const info = extractErrorMessage(err, locale)
      pushToast({ title: bi(locale, 'Purge failed', 'فشل مسح التخزين المؤقت'), description: info.message, tone: info.unknownOutcome ? 'warn' : 'bad' })
    }
  }

  const saveAutoDns = async () => {
    if (!autoDns || savingAutoDns) return
    setSavingAutoDns(true)
    try {
      await apiPut<AutoDnsResponse>('/api/server/sec/auto-dns', {
        expectedRevision: autoDnsForm.values.revision,
        policy: {
          enabled: autoEnabled,
          ttl: Number.parseInt(autoTtl, 10) || 3600,
          proxied: autoProxied,
        },
      })
      autoDnsForm.markSaved()
      pushToast({ title: bi(locale, 'Auto-DNS policy saved', 'تم حفظ سياسة Auto-DNS'), tone: 'ok' })
      await autoDnsResource.reload()
    } catch (err) {
      pushToast({ title: bi(locale, 'Failed to save Auto-DNS', 'فشل حفظ سياسة Auto-DNS'), description: extractErrorMessage(err, locale).message, tone: 'bad' })
    } finally {
      setSavingAutoDns(false)
    }
  }

  const linkColumns = useMemo<DataTableColumn<ProviderLink>[]>(() => [
    {
      id: 'domain',
      header: bi(locale, 'Domain', 'النطاق'),
      cell: r => <Bdi className="font-mono font-medium text-text">{r.domain}</Bdi>,
      sortValue: r => r.domain,
      mobileRole: 'primary',
    },
    {
      id: 'account',
      header: bi(locale, 'Provider account', 'حساب المزود'),
      cell: r => <span className="text-text-2">{accountMap.get(r.accountId) ?? r.accountId}</span>,
      sortValue: r => accountMap.get(r.accountId) ?? '',
      mobileRole: 'secondary',
    },
    {
      id: 'zoneId',
      header: bi(locale, 'Zone ID', 'معرّف المنطقة'),
      cell: r => <Bdi className="font-mono text-[12px] text-muted">{r.zoneId}</Bdi>,
    },
    {
      id: 'linkedAt',
      header: bi(locale, 'Linked', 'تاريخ الربط'),
      cell: r => <Bdi data-ds-ts="true">{formatTimestamp(r.linkedAt, locale)}</Bdi>,
      mobileRole: 'metric',
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: r => (
        <div className="inline-flex items-center justify-end gap-2">
          <Button variant="secondary" size="sm" onClick={() => void handleInspectZone(r.domain)}>
            {bi(locale, 'Inspect', 'فحص')}
          </Button>
          <Button variant="secondary" size="sm" onClick={() => void handlePurgeCache(r.domain)}>
            {bi(locale, 'Purge cache', 'مسح الكاش')}
          </Button>
          <Button variant="ghost" size="sm" iconOnly aria-label={bi(locale, `Unlink ${r.domain}`, `فك ربط ${r.domain}`)} onClick={() => setUnlinkDomain(r)}>
            <Trash2 className="size-4 text-bad" aria-hidden="true" />
          </Button>
        </div>
      ),
    },
  ], [locale, t, accountMap])

  const accountColumns = useMemo<DataTableColumn<ProviderAccount>[]>(() => [
    {
      id: 'label',
      header: bi(locale, 'Label', 'التسمية'),
      cell: r => <span className="font-medium text-text">{r.label}</span>,
      sortValue: r => r.label,
      mobileRole: 'primary',
    },
    {
      id: 'provider',
      header: bi(locale, 'Provider', 'المزود'),
      cell: r => <StatusBadge tone="info" label={r.provider} />,
      mobileRole: 'secondary',
    },
    {
      id: 'tokenId',
      header: bi(locale, 'Token ID', 'معرّف الرمز'),
      cell: r => <Bdi className="font-mono text-[12px] text-muted">{r.tokenId}</Bdi>,
    },
    {
      id: 'verifiedAt',
      header: bi(locale, 'Verified', 'تاريخ التحقق'),
      cell: r => <Bdi data-ds-ts="true">{formatTimestamp(r.verifiedAt, locale)}</Bdi>,
      mobileRole: 'metric',
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: r => (
        <Button variant="danger" size="sm" onClick={() => setRemoveAccount(r)}>
          {t('common.delete')}
        </Button>
      ),
    },
  ], [locale, t])

  const linksTab = loading ? (
    <TableSkeleton rows={5} columns={5} />
  ) : error ? (
    <ErrorState message={error.message} unknownOutcome={error.unknownOutcome} onRetry={() => void loadProviders()} />
  ) : (
    <DataTable
      rows={data?.links ?? []}
      columns={linkColumns}
      getRowId={r => r.domain}
      getRowLabel={r => r.domain}
      searchable
      emptyTitle={bi(locale, 'No domains linked to Cloudflare', 'لا توجد نطاقات مرتبطة بـ Cloudflare')}
      emptyDescription={bi(locale, 'Connect a Cloudflare API token first, then link a hosted domain to compare records and purge cache.', 'اربط رمز Cloudflare API أولاً، ثم اربط نطاقاً مستضافاً لمقارنة السجلات.')}
      emptyAction={
        data && data.accounts.length > 0 ? (
          <Button variant="primary" size="sm" leadingIcon={<Link2 className="size-4" />} onClick={() => setLinkOpen(true)}>
            {bi(locale, 'Link domain', 'ربط نطاق')}
          </Button>
        ) : (
          <Button variant="primary" size="sm" leadingIcon={<Plus className="size-4" />} onClick={() => setConnectOpen(true)}>
            {bi(locale, 'Connect provider', 'ربط مزود')}
          </Button>
        )
      }
      toolbarExtra={
        <Button
          variant="secondary"
          size="sm"
          leadingIcon={<Link2 className="size-4" />}
          disabled={!data || data.accounts.length === 0}
          onClick={() => setLinkOpen(true)}
        >
          {bi(locale, 'Link domain', 'ربط نطاق')}
        </Button>
      }
    />
  )

  const accountsTab = (
    <DataTable
      rows={data?.accounts ?? []}
      columns={accountColumns}
      getRowId={r => r.id}
      getRowLabel={r => r.label}
      searchable
      emptyTitle={bi(locale, 'No provider accounts connected', 'لا توجد حسابات مزود متصلة')}
      emptyDescription={bi(locale, 'Only Cloudflare API tokens are supported.', 'يتم دعم رموز Cloudflare API فقط حالياً.')}
      emptyAction={
        <Button variant="primary" size="sm" leadingIcon={<Plus className="size-4" />} onClick={() => setConnectOpen(true)}>
          {bi(locale, 'Connect provider', 'ربط مزود')}
        </Button>
      }
    />
  )

  const inspectTab = (
    <div className="space-y-6">
      <Card>
        <CardHeader
          title={bi(locale, 'Cloudflare zone comparison', 'مقارنة منطقة Cloudflare')}
          subtitle={bi(locale, 'Compare local saved DNS records with live Cloudflare zone records.', 'مقارنة سجلات DNS المحفوظة محلياً مع سجلات Cloudflare الحية.')}
          actions={
            <div className="flex items-center gap-2">
              <Select
                value={inspectDomain}
                onValueChange={val => void handleInspectZone(val)}
                ariaLabel={bi(locale, 'Linked domain', 'النطاق المرتبط')}
                className="w-52"
                placeholder={bi(locale, 'Select a linked domain', 'اختر نطاقاً مرتبطاً')}
                options={(data?.links ?? []).map(l => ({ value: l.domain, label: l.domain }))}
              />
              <Button variant="secondary" size="sm" loading={zoneLoading} disabled={!inspectDomain} onClick={() => void handleInspectZone(inspectDomain)}>
                {t('common.refresh')}
              </Button>
            </div>
          }
        />
        <CardBody>
          {zoneDetail ? (
            <div className="space-y-4">
              <div className="flex flex-wrap items-center gap-4 text-[13px]">
                <StatusBadge tone={zoneDetail.status === 'active' ? 'ok' : 'warn'} label={stateLabel(locale, zoneDetail.status)} />
                <span>SSL: <Bdi className="font-mono">{zoneDetail.sslMode}</Bdi></span>
                <span>NS: <Bdi className="font-mono">{zoneDetail.nameServers.join(', ')}</Bdi></span>
                <span className="text-muted"><Bdi data-ds-ts="true">{formatTimestamp(zoneDetail.observedAt, locale)}</Bdi></span>
              </div>
              <DataTable
                rows={zoneDetail.records}
                getRowId={r => `${r.name}-${r.type}`}
                getRowLabel={r => `${r.name} ${r.type}`}
                searchable
                columns={[
                  { id: 'name', header: bi(locale, 'Name', 'الاسم'), cell: r => <Bdi className="font-mono text-[13px]">{r.name}</Bdi>, mobileRole: 'primary' },
                  { id: 'type', header: bi(locale, 'Type', 'النوع'), cell: r => <StatusBadge tone="neutral" label={r.type} />, mobileRole: 'secondary' },
                  { id: 'local', header: bi(locale, 'This server', 'هذا الخادم'), cell: r => <Bdi className="font-mono text-[12px]">{r.local.join('; ') || '—'}</Bdi> },
                  { id: 'cf', header: 'Cloudflare', cell: r => <Bdi className="font-mono text-[12px]">{r.cloudflare.join('; ') || '—'}</Bdi> },
                  {
                    id: 'state',
                    header: t('common.status'),
                    cell: r => (
                      <StatusBadge
                        tone={r.state === 'match' ? 'ok' : r.state === 'differs' ? 'warn' : 'info'}
                        label={stateLabel(locale, r.state)}
                      />
                    ),
                    mobileRole: 'metric',
                  },
                ]}
              />
            </div>
          ) : (
            <p className="text-[13px] text-muted">
              {bi(locale, 'Select a linked domain to inspect its Cloudflare zone and DNS records.', 'اختر نطاقاً مرتبطاً لفحص منطقة Cloudflare وسجلاتها.')}
            </p>
          )}
        </CardBody>
      </Card>
    </div>
  )

  const autoDnsTab = (
    <Card>
      <CardHeader
        title={bi(locale, 'Automatic DNS publishing', 'نشر DNS التلقائي')}
        subtitle={bi(locale, 'Automatically publish an A record to linked Cloudflare zones when a new site is created.', 'نشر سجل A تلقائياً في مناطق Cloudflare المرتبطة عند إنشاء موقع جديد.')}
      />
      <CardBody>
        {!autoDns ? (
          <Button variant="secondary" onClick={() => void loadAutoDns()}>
            {bi(locale, 'Load Auto-DNS settings', 'تحميل إعدادات Auto-DNS')}
          </Button>
        ) : (
          <div className="ds-form">
            <LiveFormNotice form={autoDnsForm} />
            <Switch
              checked={autoEnabled}
              onCheckedChange={setAutoEnabled}
              label={bi(locale, 'Enable automatic DNS record publishing', 'تفعيل النشر التلقائي لسجلات DNS')}
            />
            <Switch
              checked={autoProxied}
              onCheckedChange={setAutoProxied}
              label={bi(locale, 'Proxy new records through Cloudflare', 'تمرير السجلات الجديدة عبر وكيل Cloudflare')}
            />
            <Field label={bi(locale, 'Default TTL (1 = Automatic, or 60–86400)', 'TTL الافتراضي (1 = تلقائي، أو 60–86400)')}>
              {({ id, describedBy, invalid }) => (
                <Input id={id} aria-describedby={describedBy} aria-invalid={invalid || undefined} type="number" min={1} max={86400} technicalLtr value={autoTtl} onChange={e => setAutoTtl(e.target.value)} />
              )}
            </Field>
          </div>
        )}
      </CardBody>
      {autoDns && (
        <CardFooter>
          <Button variant="primary" loading={savingAutoDns} onClick={() => void saveAutoDns()}>
            {t('common.save')}
          </Button>
        </CardFooter>
      )}
    </Card>
  )

  const tabItems: TabItem[] = [
    { value: 'links', label: bi(locale, 'Linked domains', 'النطاقات المرتبطة'), content: linksTab },
    { value: 'accounts', label: bi(locale, 'Provider accounts', 'حسابات المزود'), content: accountsTab },
    { value: 'inspect', label: bi(locale, 'Zone inspector', 'فاحص المنطقة'), content: inspectTab },
    { value: 'records', label: bi(locale, 'Provider records', 'سجلات المزود'), content: <ProviderRecords domains={(data?.links ?? []).map(link => link.domain)} /> },
    { value: 'autodns', label: bi(locale, 'Auto-DNS', 'DNS التلقائي (Auto-DNS)'), content: autoDnsTab },
  ]

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state={data && data.accounts.length > 0 ? 'verified' : (page.disposition ?? 'unavailable')} />}
        primaryAction={{
          label: bi(locale, 'Connect provider', 'ربط مزود'),
          icon: <Cloud className="size-4" />,
          onClick: () => setConnectOpen(true),
        }}
        secondaryActions={[
          {
            id: 'refresh',
            label: t('common.refresh'),
            icon: <RefreshCw className="size-4" />,
            onSelect: () => {
              void loadProviders()
            },
          },
        ]}
      />

      <Tabs
        items={tabItems}
        value={activeTab}
        onValueChange={(next) => {
          setActiveTab(next)
          if (next === 'autodns' && !autoDns) void loadAutoDns()
        }}
      />

      <Dialog
        open={connectOpen}
        onOpenChange={setConnectOpen}
        title={bi(locale, 'Connect Cloudflare account', 'ربط حساب Cloudflare')}
        description={bi(locale, 'Use a user API token from your Cloudflare profile. Cloudflare confirms it before it is saved.', 'استخدم رمز API لمستخدم من ملفك الشخصي في Cloudflare، ويؤكده Cloudflare قبل الحفظ.')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setConnectOpen(false)} disabled={connecting}>{t('common.cancel')}</Button>
            <Button variant="primary" loading={connecting} onClick={() => void handleConnectProvider()}>{bi(locale, 'Connect', 'ربط')}</Button>
          </>
        }
      >
        <div className="ds-form">
          <Field label={bi(locale, 'Account label', 'اسم الحساب')} required>
            {({ id, describedBy, invalid }) => (
              <Input id={id} aria-describedby={describedBy} aria-invalid={invalid || undefined} value={label} onChange={e => setLabel(e.target.value)} placeholder={bi(locale, 'Production Cloudflare', 'Cloudflare الإنتاج')} />
            )}
          </Field>
          <Field label={bi(locale, 'Cloudflare API token', 'رمز Cloudflare API')} required>
            {({ id, describedBy, invalid }) => (
              <Input id={id} aria-describedby={describedBy} aria-invalid={invalid || undefined} type="password" allowPasswordToggle technicalLtr value={token} onChange={e => setToken(e.target.value)} />
            )}
          </Field>
          {connectError && <ErrorState message={connectError} />}
        </div>
      </Dialog>

      <Dialog
        open={linkOpen}
        onOpenChange={setLinkOpen}
        title={bi(locale, 'Link domain to Cloudflare', 'ربط نطاق بـ Cloudflare')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setLinkOpen(false)} disabled={linking}>{t('common.cancel')}</Button>
            <Button variant="primary" loading={linking} disabled={!linkDomain || !linkAccountId} onClick={() => void handleLinkDomain()}>{bi(locale, 'Link', 'ربط')}</Button>
          </>
        }
      >
        <div className="ds-form">
          <Field label={bi(locale, 'Hosted domain', 'النطاق المستضاف')} required>
            {({ id, describedBy, invalid }) => (
              <Select
                id={id}
                ariaDescribedBy={describedBy}
                invalid={invalid}
                value={linkDomain}
                onValueChange={setLinkDomain}
                options={(data?.domains ?? []).filter(d => !data?.links.some(l => l.domain === d)).map(d => ({ value: d, label: d }))}
              />
            )}
          </Field>
          <Field label={bi(locale, 'Provider account', 'حساب المزود')} required>
            {({ id, describedBy, invalid }) => (
              <Select
                id={id}
                ariaDescribedBy={describedBy}
                invalid={invalid}
                value={linkAccountId}
                onValueChange={setLinkAccountId}
                options={(data?.accounts ?? []).map(a => ({ value: a.id, label: a.label }))}
              />
            )}
          </Field>
        </div>
      </Dialog>

      <ConfirmDialog
        reversible={false}
        open={Boolean(removeAccount)}
        onOpenChange={(open) => {
          if (!open) setRemoveAccount(null)
        }}
        title={bi(locale, 'Remove provider account', 'إزالة حساب المزود')}
        description={bi(locale, 'The account and its saved token are deleted and all its domains are unlinked. Records at the provider stay.', 'يُحذف الحساب ورمزه المحفوظ ويُفك ارتباط جميع نطاقاته، وتبقى السجلات لدى المزود.')}
        targetLabel={removeAccount?.label ?? ''}
        destructive
        confirmLabel={t('common.delete')}
        onConfirm={async () => {
          if (!removeAccount || !data) return
          await apiPost<ProvidersResponse>('/api/server/sec/dns-providers/accounts/remove', {
            accountId: removeAccount.id,
            expectedRevision: data.revision,
          })
          pushToast({ title: bi(locale, 'Provider account removed', 'تمت إزالة حساب المزود'), tone: 'ok' })
          await loadProviders()
        }}
      />

      <ConfirmDialog
        reversible
        open={Boolean(unlinkDomain)}
        onOpenChange={(open) => {
          if (!open) setUnlinkDomain(null)
        }}
        title={bi(locale, 'Unlink domain', 'فك ربط النطاق')}
        description={bi(locale, 'The panel no longer updates this domain at Cloudflare. Its records there stay, and you can link it again.', 'لن تُحدّث اللوحة هذا النطاق لدى Cloudflare. تبقى سجلاته هناك ويمكنك ربطه من جديد.')}
        targetLabel={unlinkDomain?.domain ?? ''}
        destructive
        confirmLabel={bi(locale, 'Unlink', 'فك الربط')}
        onConfirm={async () => {
          if (!unlinkDomain || !data) return
          await apiPost<ProvidersResponse>('/api/server/sec/dns-providers/links/remove', {
            domain: unlinkDomain.domain,
            expectedRevision: data.revision,
          })
          pushToast({ title: bi(locale, 'Domain unlinked', 'تم فك ربط النطاق'), tone: 'ok' })
          await loadProviders()
        }}
      />
    </div>
  )
}
