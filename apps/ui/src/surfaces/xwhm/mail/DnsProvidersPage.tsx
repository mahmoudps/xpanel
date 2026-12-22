import { Cloud, Link2, Plus, RefreshCw, Trash2 } from 'lucide-react'
import { useMemo, useState } from 'react'
import { Bdi, DateCell } from '../../../components/Bdi.tsx'
import { CutNotice } from '../../../components/CutNotice.tsx'
import { Button } from '../../../components/Button.tsx'
import { Card, CardBody, CardFooter, CardHeader } from '../../../components/Card.tsx'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { DataTable, type DataTableColumn, type RowAction } from '../../../components/DataTable.tsx'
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
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import {
  buildBreadcrumbs,
  extractErrorMessage,
  formatTimestamp,
  type WorkspacePageProps,
} from './shared.tsx'
import { ProviderRecords } from './ProviderRecords.tsx'
import { stateLabel } from '../../../lib/state-labels.ts'
import './messages.ts'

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
          pushToast({ title: translate(locale, 'xwhmMail.dnsProviders.autodnsUnavailable'), description: extractErrorMessage(err, locale).message, tone: 'warn' })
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
      pushToast({ title: translate(locale, 'xwhmMail.dnsProviders.cloudflareAccountConnected'), tone: 'ok' })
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
      pushToast({ title: translate(locale, 'xwhmMail.dnsProviders.domainLinkedCloudflare'), description: linkDomain, tone: 'ok' })
      await loadProviders()
    } catch (err) {
      pushToast({ title: translate(locale, 'xwhmMail.dnsProviders.linkFailed'), description: extractErrorMessage(err, locale).message, tone: 'bad' })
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
      pushToast({ title: translate(locale, 'xwhmMail.dnsProviders.cloudflareCachePurged'), description: domainName, tone: 'ok' })
    } catch (err) {
      const info = extractErrorMessage(err, locale)
      pushToast({ title: translate(locale, 'xwhmMail.dnsProviders.purgeFailed'), description: info.message, tone: info.unknownOutcome ? 'warn' : 'bad' })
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
      pushToast({ title: translate(locale, 'xwhmMail.dnsProviders.autodnsPolicySaved'), tone: 'ok' })
      await autoDnsResource.reload()
    } catch (err) {
      pushToast({ title: translate(locale, 'xwhmMail.dnsProviders.failedSaveAutodns'), description: extractErrorMessage(err, locale).message, tone: 'bad' })
    } finally {
      setSavingAutoDns(false)
    }
  }

  const linkColumns = useMemo<DataTableColumn<ProviderLink>[]>(() => [
    {
      id: 'domain',
      header: translate(locale, 'xwhmMail.common.domain'),
      cell: r => <Bdi className="font-mono font-medium text-text">{r.domain}</Bdi>,
      sortValue: r => r.domain,
      mobileRole: 'primary',
    },
    {
      id: 'account',
      header: translate(locale, 'xwhmMail.dnsProviders.providerAccount'),
      cell: r => <span className="text-text-2">{accountMap.get(r.accountId) ?? r.accountId}</span>,
      sortValue: r => accountMap.get(r.accountId) ?? '',
      mobileRole: 'secondary',
    },
    {
      id: 'zoneId',
      header: translate(locale, 'xwhmMail.dnsProviders.zoneId'),
      cell: r => <Bdi className="font-mono text-[12px] text-muted">{r.zoneId}</Bdi>,
    },
    {
      id: 'linkedAt',
      header: translate(locale, 'xwhmMail.dnsProviders.linked'),
      cell: r => <DateCell>{formatTimestamp(r.linkedAt, locale)}</DateCell>,
      mobileRole: 'metric',
    },
  ], [locale, accountMap])

  const linkActions: readonly RowAction<ProviderLink>[] = [
    {
      id: 'inspect',
      action: r => (
        <Button variant="secondary" size="sm" onClick={() => void handleInspectZone(r.domain)}>
          {translate(locale, 'xwhmMail.dnsProviders.inspect')}
        </Button>
      ),
    },
    {
      id: 'purge',
      action: r => (
        <Button variant="secondary" size="sm" onClick={() => void handlePurgeCache(r.domain)}>
          {translate(locale, 'xwhmMail.dnsProviders.purgeCache')}
        </Button>
      ),
    },
    {
      id: 'unlink',
      action: r => (
        <Button variant="ghost" size="sm" iconOnly aria-label={translate(locale, 'xwhmMail.dnsProviders.unlinkDomain', { domain: r.domain })} onClick={() => setUnlinkDomain(r)}>
          <Trash2 className="size-4 text-bad" aria-hidden="true" />
        </Button>
      ),
    },
  ]

  const accountColumns = useMemo<DataTableColumn<ProviderAccount>[]>(() => [
    {
      id: 'label',
      header: translate(locale, 'xwhmMail.dnsProviders.label'),
      cell: r => <span className="font-medium text-text">{r.label}</span>,
      sortValue: r => r.label,
      mobileRole: 'primary',
    },
    {
      id: 'provider',
      header: translate(locale, 'xwhmMail.dnsProviders.provider'),
      cell: r => <StatusBadge tone="info" label={r.provider} />,
      mobileRole: 'secondary',
    },
    {
      id: 'tokenId',
      header: translate(locale, 'xwhmMail.dnsProviders.tokenId'),
      cell: r => <Bdi className="font-mono text-[12px] text-muted">{r.tokenId}</Bdi>,
    },
    {
      id: 'verifiedAt',
      header: translate(locale, 'xwhmMail.dnsProviders.verified'),
      cell: r => <DateCell>{formatTimestamp(r.verifiedAt, locale)}</DateCell>,
      mobileRole: 'metric',
    },
  ], [locale])

  const accountActions: readonly RowAction<ProviderAccount>[] = [
    {
      id: 'delete',
      action: r => (
        <Button variant="danger" size="sm" onClick={() => setRemoveAccount(r)}>
          {t('common.delete')}
        </Button>
      ),
    },
  ]

  const linksTab = loading ? (
    <TableSkeleton rows={5} columns={5} />
  ) : error ? (
    <ErrorState message={error.message} unknownOutcome={error.unknownOutcome} onRetry={() => void loadProviders()} />
  ) : (
    <DataTable
      rows={data?.links ?? []}
      columns={linkColumns}
      rowActions={linkActions}
      getRowId={r => r.domain}
      getRowLabel={r => r.domain}
      searchable
      emptyTitle={translate(locale, 'xwhmMail.dnsProviders.noDomainsLinkedCloudflare')}
      emptyDescription={translate(locale, 'xwhmMail.dnsProviders.connectCloudflareApiTokenFirst')}
      emptyAction={
        data && data.accounts.length > 0 ? (
          <Button variant="primary" size="sm" leadingIcon={<Link2 className="size-4" />} onClick={() => setLinkOpen(true)}>
            {translate(locale, 'xwhmMail.dnsProviders.linkDomain')}
          </Button>
        ) : (
          <Button variant="primary" size="sm" leadingIcon={<Plus className="size-4" />} onClick={() => setConnectOpen(true)}>
            {translate(locale, 'xwhmMail.dnsProviders.connectProvider')}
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
          {translate(locale, 'xwhmMail.dnsProviders.linkDomain')}
        </Button>
      }
    />
  )

  const accountsTab = (
    <DataTable
      rows={data?.accounts ?? []}
      columns={accountColumns}
      rowActions={accountActions}
      getRowId={r => r.id}
      getRowLabel={r => r.label}
      searchable
      emptyTitle={translate(locale, 'xwhmMail.dnsProviders.noProviderAccountsConnected')}
      emptyDescription={translate(locale, 'xwhmMail.dnsProviders.onlyCloudflareApiTokensSupported')}
      emptyAction={
        <Button variant="primary" size="sm" leadingIcon={<Plus className="size-4" />} onClick={() => setConnectOpen(true)}>
          {translate(locale, 'xwhmMail.dnsProviders.connectProvider')}
        </Button>
      }
    />
  )

  const inspectTab = (
    <div className="space-y-6">
      <Card>
        <CardHeader
          title={translate(locale, 'xwhmMail.dnsProviders.cloudflareZoneComparison')}
          subtitle={translate(locale, 'xwhmMail.dnsProviders.compareLocalSavedDnsRecords')}
          actions={
            <div className="flex items-center gap-2">
              <Select
                value={inspectDomain}
                onValueChange={val => void handleInspectZone(val)}
                ariaLabel={translate(locale, 'xwhmMail.common.linkedDomain')}
                className="w-52"
                placeholder={translate(locale, 'xwhmMail.dnsProviders.selectLinkedDomain')}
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
                toolbarExtra={zoneDetail.truncated && <CutNotice shown={zoneDetail.records.length} />}
                columns={[
                  { id: 'name', header: translate(locale, 'xwhmMail.common.name'), cell: r => <Bdi className="font-mono text-[13px]">{r.name}</Bdi>, mobileRole: 'primary' },
                  { id: 'type', header: translate(locale, 'xwhmMail.common.type'), cell: r => <StatusBadge tone="neutral" label={r.type} />, mobileRole: 'secondary' },
                  { id: 'local', header: translate(locale, 'xwhmMail.dnsProviders.server'), cell: r => <Bdi className="font-mono text-[12px]">{r.local.join('; ') || '—'}</Bdi> },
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
              {translate(locale, 'xwhmMail.dnsProviders.selectLinkedDomainInspectCloudflare')}
            </p>
          )}
        </CardBody>
      </Card>
    </div>
  )

  const autoDnsTab = (
    <Card>
      <CardHeader
        title={translate(locale, 'xwhmMail.dnsProviders.automaticDnsPublishing')}
        subtitle={translate(locale, 'xwhmMail.dnsProviders.automaticallyPublishRecordLinkedCloudflare')}
      />
      <CardBody>
        {!autoDns ? (
          <Button variant="secondary" onClick={() => void loadAutoDns()}>
            {translate(locale, 'xwhmMail.dnsProviders.loadAutodnsSettings')}
          </Button>
        ) : (
          <div className="ds-form">
            <LiveFormNotice form={autoDnsForm} />
            <div className="flex flex-wrap items-end gap-x-8 gap-y-2">
              <Switch
                className="max-sm:w-full"
                checked={autoEnabled}
                onCheckedChange={setAutoEnabled}
                label={translate(locale, 'xwhmMail.dnsProviders.enableAutomaticDnsRecordPublishing')}
              />
              <Switch
                className="max-sm:w-full"
                checked={autoProxied}
                onCheckedChange={setAutoProxied}
                label={translate(locale, 'xwhmMail.dnsProviders.proxyNewRecordsThroughCloudflare')}
              />
              <Field className="w-full sm:w-72" label={translate(locale, 'xwhmMail.dnsProviders.defaultTtl1Automatic60')}>
                {({ id, describedBy, invalid }) => (
                  <Input id={id} aria-describedby={describedBy} aria-invalid={invalid || undefined} type="number" min={1} max={86400} technicalLtr value={autoTtl} onChange={e => setAutoTtl(e.target.value)} />
                )}
              </Field>
            </div>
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
    { value: 'links', label: translate(locale, 'xwhmMail.dnsProviders.linkedDomains'), content: linksTab },
    { value: 'accounts', label: translate(locale, 'xwhmMail.dnsProviders.providerAccounts'), content: accountsTab },
    { value: 'inspect', label: translate(locale, 'xwhmMail.dnsProviders.zoneInspector'), content: inspectTab },
    { value: 'records', label: translate(locale, 'xwhmMail.dnsProviders.providerRecords'), content: <ProviderRecords domains={(data?.links ?? []).map(link => link.domain)} /> },
    { value: 'autodns', label: translate(locale, 'xwhmMail.dnsProviders.autodns'), content: autoDnsTab },
  ]

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state={data && data.accounts.length > 0 ? 'verified' : (page.disposition ?? 'unavailable')} />}
        primaryAction={{
          label: translate(locale, 'xwhmMail.dnsProviders.connectProvider'),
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
        title={translate(locale, 'xwhmMail.dnsProviders.connectCloudflareAccount')}
        description={translate(locale, 'xwhmMail.dnsProviders.useUserApiTokenCloudflare')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setConnectOpen(false)} disabled={connecting}>{t('common.cancel')}</Button>
            <Button variant="primary" loading={connecting} onClick={() => void handleConnectProvider()}>{translate(locale, 'xwhmMail.dnsProviders.connect')}</Button>
          </>
        }
      >
        <div className="ds-form">
          <Field label={translate(locale, 'xwhmMail.dnsProviders.accountLabel')} required>
            {({ id, describedBy, invalid }) => (
              <Input id={id} aria-describedby={describedBy} aria-invalid={invalid || undefined} value={label} onChange={e => setLabel(e.target.value)} placeholder={translate(locale, 'xwhmMail.dnsProviders.productionCloudflare')} />
            )}
          </Field>
          <Field label={translate(locale, 'xwhmMail.dnsProviders.cloudflareApiToken')} required>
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
        title={translate(locale, 'xwhmMail.dnsProviders.linkDomainCloudflare')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setLinkOpen(false)} disabled={linking}>{t('common.cancel')}</Button>
            <Button variant="primary" loading={linking} disabled={!linkDomain || !linkAccountId} onClick={() => void handleLinkDomain()}>{translate(locale, 'xwhmMail.dnsProviders.link')}</Button>
          </>
        }
      >
        <div className="ds-form">
          <Field label={translate(locale, 'xwhmMail.common.hostedDomain')} required>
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
          <Field label={translate(locale, 'xwhmMail.dnsProviders.providerAccount')} required>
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
        title={translate(locale, 'xwhmMail.dnsProviders.removeProviderAccount')}
        description={translate(locale, 'xwhmMail.dnsProviders.accountSavedTokenDeletedAll')}
        targetLabel={removeAccount?.label ?? ''}
        destructive
        confirmLabel={t('common.delete')}
        onConfirm={async () => {
          if (!removeAccount || !data) return
          await apiPost<ProvidersResponse>('/api/server/sec/dns-providers/accounts/remove', {
            accountId: removeAccount.id,
            expectedRevision: data.revision,
          })
          pushToast({ title: translate(locale, 'xwhmMail.dnsProviders.providerAccountRemoved'), tone: 'ok' })
          await loadProviders()
        }}
      />

      <ConfirmDialog
        reversible
        open={Boolean(unlinkDomain)}
        onOpenChange={(open) => {
          if (!open) setUnlinkDomain(null)
        }}
        title={translate(locale, 'xwhmMail.dnsProviders.unlinkDomainTitle')}
        description={translate(locale, 'xwhmMail.dnsProviders.panelNoLongerUpdatesDomain')}
        targetLabel={unlinkDomain?.domain ?? ''}
        destructive
        confirmLabel={translate(locale, 'xwhmMail.dnsProviders.unlink')}
        onConfirm={async () => {
          if (!unlinkDomain || !data) return
          await apiPost<ProvidersResponse>('/api/server/sec/dns-providers/links/remove', {
            domain: unlinkDomain.domain,
            expectedRevision: data.revision,
          })
          pushToast({ title: translate(locale, 'xwhmMail.dnsProviders.domainUnlinked'), tone: 'ok' })
          await loadProviders()
        }}
      />
    </div>
  )
}
