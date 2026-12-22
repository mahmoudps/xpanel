import { Plus, RefreshCw, Save, Trash2 } from 'lucide-react'
import { useMemo, useState } from 'react'
import {
  Bdi,
  Button,
  Card,
  CardBody,
  CardFooter,
  CardHeader,
  ConfirmDialog,
  DataTable,
  Drawer,
  ErrorState,
  Field,
  Input,
  LiveFormNotice,
  LiveReadState,
  PageHeader,
  Skeleton,
  StatStrip,
  StatusBadge,
  Tabs,
  useToast,
  type DataTableColumn,
  type RowAction,
} from '../../../components/index.ts'
import { apiDelete, apiGet, apiPost, apiPut } from '../../../lib/api-client.ts'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import { DynamicDnsSection } from './DynamicDnsSection.tsx'
import {
  extractErrorInfo,
  formatCount,
  formatTimestamp,
  parseCommaOrLineList,
  usePageIdentity,
  type WorkspacePageProps,
} from './shared.tsx'
import { FrpTab } from './FrpTab.tsx'
import { stateLabel } from '../../../lib/state-labels.ts'
import { translate } from '../../../lib/i18n.tsx'
import './messages.ts'

interface NetworkRoute {
  readonly destination: string
  readonly gateway: string | null
  readonly device: string | null
  readonly metric: number | null
}

interface NetworkObservationResponse {
  readonly observedAt: string
  readonly hostname: { readonly state: string; readonly value: string | null }
  readonly resolvers: { readonly state: string; readonly value: readonly string[] }
  readonly interfaces: {
    readonly state: string
    readonly items: readonly {
      readonly name: string
      readonly operstate: string
      readonly mtu: number | null
      readonly loopback: boolean
      readonly addresses: readonly { readonly family: 4 | 6; readonly address: string; readonly prefixLength: number; readonly scope: string }[]
    }[]
  }
  readonly routes4: { readonly items: readonly NetworkRoute[] }
  readonly routes6: { readonly items: readonly NetworkRoute[] }
  readonly hostnameComparison: string
  readonly pool: readonly { readonly address: string; readonly interfaceName: string; readonly status: string }[]
}

interface DomainForwardRow {
  readonly domain: string
  readonly url: string
  readonly ip: string
  readonly createdAt: string
}

export default function NetworkingPage(props: WorkspacePageProps) {
  const { locale, t, pageTitle, breadcrumbs, capabilityState } = usePageIdentity(props)
  const { pushToast } = useToast()

  const { data, loading, error: loadError, reload: loadAll } = useLiveResource(async (signal) => {
    const [netRes, fwdRes, remoteRes] = await Promise.all([
      apiGet<NetworkObservationResponse>('/api/server/server-observation/network', { signal }),
      apiGet<{ revision: string; forwards: readonly DomainForwardRow[] }>('/api/server/domain-forwards', { signal }),
      apiGet<{ lists: { smtp: readonly string[]; nameservers: readonly string[] } }>('/api/server/remote-service-ips', { signal }),
    ])
    return { network: netRes, forwards: { revision: fwdRes.revision, items: fwdRes.forwards }, remote: remoteRes.lists }
  })
  const network = data?.network ?? null
  const forwards = data?.forwards ?? { revision: '', items: [] }
  const error = loadError ? extractErrorInfo(loadError, locale) : null

  const savedRemote = useMemo(
    () => (data ? { remoteSmtp: data.remote.smtp.join('\n'), remoteNs: data.remote.nameservers.join('\n') } : null),
    [data],
  )
  const remoteForm = useLiveForm(savedRemote, { remoteSmtp: '', remoteNs: '' })
  const { remoteSmtp, remoteNs } = remoteForm.values
  const setRemoteSmtp = (value: string) => remoteForm.set('remoteSmtp', value)
  const setRemoteNs = (value: string) => remoteForm.set('remoteNs', value)

  const [tab, setTab] = useState('interfaces')
  const [forwardDrawer, setForwardDrawer] = useState(false)
  const [removingForward, setRemovingForward] = useState<DomainForwardRow | null>(null)
  const [fwdDomain, setFwdDomain] = useState('')
  const [fwdUrl, setFwdUrl] = useState('')
  const [submitting, setSubmitting] = useState(false)

  const handleSaveRemoteIps = async () => {
    setSubmitting(true)
    try {
      const res = await apiPut<{ dns: { state: 'applied' | 'unavailable' } }>('/api/server/remote-service-ips', {
        smtp: parseCommaOrLineList(remoteSmtp),
        nameservers: parseCommaOrLineList(remoteNs),
      })
      remoteForm.markSaved()
      pushToast({
        title: translate(locale, 'xwhmServer.networking.remoteServiceIpsSaved'),
        ...(res.dns.state === 'applied'
          ? { tone: 'ok' as const }
          : {
              tone: 'warn' as const,
              description: translate(locale, 'xwhmServer.networking.powerdnsDoesNotLetNameservers'),
            }),
      })
      await loadAll()
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      pushToast({ title: t('states.actionFailed', { action: t('xwhmServer.networking.saveRemoteIps') }), description: info.message, tone: 'bad' })
    } finally {
      setSubmitting(false)
    }
  }

  const handleAddForward = async () => {
    setSubmitting(true)
    try {
      await apiPost('/api/server/domain-forwards', {
        domain: fwdDomain.trim(),
        url: fwdUrl.trim(),
        expectedRevision: forwards.revision,
      })
      setForwardDrawer(false)
      setFwdDomain('')
      setFwdUrl('')
      pushToast({ title: translate(locale, 'xwhmServer.networking.domainForwardCreated'), tone: 'ok' })
      await loadAll()
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      pushToast({ title: t('states.actionFailed', { action: t('xwhmServer.networking.addDomainForward') }), description: info.message, tone: 'bad' })
    } finally {
      setSubmitting(false)
    }
  }

  const ifaceColumns = useMemo<DataTableColumn<NetworkObservationResponse['interfaces']['items'][number]>[]>(() => [
    {
      id: 'name',
      header: translate(locale, 'xwhmServer.common.interface'),
      cell: row => (
        <div>
          <div className="font-mono font-semibold"><Bdi>{row.name}</Bdi></div>
          {row.loopback && <div className="text-[12px] leading-(--ds-lh-12) text-muted">{translate(locale, 'xwhmServer.networking.loopback')}</div>}
        </div>
      ),
      mobileRole: 'primary',
    },
    {
      id: 'addresses',
      header: translate(locale, 'xwhmServer.networking.addresses'),
      cell: row => (
        <div className="font-mono text-[12px] text-text-2 space-y-0.5">
          {row.addresses.map((a, idx) => (
            <div key={idx}>
              <Bdi>{a.address}/{a.prefixLength}</Bdi>
            </div>
          ))}
        </div>
      ),
      mobileRole: 'secondary',
    },
    {
      id: 'mtu',
      header: 'MTU',
      cell: row => <span className="tabular-nums">{formatCount(row.mtu, locale)}</span>,
      numeric: true,
      mobileRole: 'metric',
    },
    {
      id: 'state',
      header: t('common.status'),
      cell: row => <StatusBadge tone={row.operstate === 'UP' ? 'ok' : 'neutral'} label={stateLabel(locale, row.operstate)} />,
    },
  ], [locale, t])

  const routes = useMemo(() => [
    ...(network?.routes4.items ?? []).map(route => ({ ...route, family: 'IPv4' })),
    ...(network?.routes6.items ?? []).map(route => ({ ...route, family: 'IPv6' })),
  ], [network])
  const routeColumns = useMemo<DataTableColumn<(typeof routes)[number]>[]>(() => [
    {
      id: 'destination',
      header: translate(locale, 'xwhmServer.networking.destination'),
      cell: row => <span className="font-mono font-semibold"><Bdi>{row.destination}</Bdi></span>,
      sortValue: row => row.destination,
      mobileRole: 'primary',
    },
    {
      id: 'gateway',
      header: translate(locale, 'xwhmServer.networking.gateway'),
      cell: row => row.gateway
        ? <span className="font-mono"><Bdi>{row.gateway}</Bdi></span>
        : <span className="text-muted">{translate(locale, 'xwhmServer.networking.directlyConnected')}</span>,
      mobileRole: 'secondary',
    },
    {
      id: 'device',
      header: translate(locale, 'xwhmServer.common.interface'),
      cell: row => row.device ? <span className="font-mono"><Bdi>{row.device}</Bdi></span> : <span className="text-muted">—</span>,
      sortValue: row => row.device ?? '',
      mobileRole: 'metric',
    },
    {
      id: 'family',
      header: translate(locale, 'xwhmServer.networking.protocol'),
      cell: row => <Bdi>{row.family}</Bdi>,
      sortValue: row => row.family,
    },
    {
      id: 'metric',
      header: translate(locale, 'xwhmServer.networking.metric'),
      cell: row => <span className="tabular-nums">{formatCount(row.metric, locale)}</span>,
      numeric: true,
    },
  ], [locale])

  const forwardColumns = useMemo<DataTableColumn<DomainForwardRow>[]>(() => [
    {
      id: 'domain',
      header: translate(locale, 'xwhmServer.common.domain'),
      cell: row => <span className="font-mono font-medium"><Bdi>{row.domain}</Bdi></span>,
      mobileRole: 'primary',
    },
    {
      id: 'url',
      header: translate(locale, 'xwhmServer.networking.targetUrl'),
      cell: row => <span className="font-mono text-[13px] text-text-2"><Bdi>{row.url}</Bdi></span>,
      mobileRole: 'secondary',
    },
    {
      id: 'ip',
      header: 'IP',
      cell: row => <span className="font-mono"><Bdi>{row.ip}</Bdi></span>,
      mobileRole: 'metric',
    },
  ], [locale])

  const forwardActions: readonly RowAction<DomainForwardRow>[] = [
    {
      id: 'delete',
      action: row => (
        <Button
          variant="ghost"
          size="sm"
          leadingIcon={<Trash2 className="size-4" />}
          aria-label={`${t('common.delete')}: ${row.domain}`}
          onClick={() => setRemovingForward(row)}
        >
          {t('common.delete')}
        </Button>
      ),
    },
  ]

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state={capabilityState} />}
        primaryAction={tab === 'remote' ? {
          label: translate(locale, 'xwhmServer.networking.saveRemoteIps'),
          icon: <Save className="size-4" />,
          disabled: loading || submitting,
          onClick: () => {
            void handleSaveRemoteIps()
          },
        } : tab === 'forwards' ? {
          label: translate(locale, 'xwhmServer.networking.addDomainForward'),
          icon: <Plus className="size-4" />,
          disabled: loading,
          onClick: () => setForwardDrawer(true),
        } : undefined}
        secondaryActions={[
          {
            id: 'refresh',
            label: t('common.refresh'),
            icon: <RefreshCw className="size-4" />,
            onSelect: () => {
              void loadAll()
            },
          },
        ]}
      />

      {error ? (
        <ErrorState message={error.message} unknownOutcome={error.unknownOutcome} onRetry={() => void loadAll()} />
      ) : loading ? (
        <div className="space-y-4">
          <Skeleton heightClass="h-28" />
          <Skeleton heightClass="h-64" />
        </div>
      ) : (
        <>
          <Tabs
            value={tab}
            onValueChange={setTab}
            items={[
              {
                value: 'interfaces',
                label: translate(locale, 'xwhmServer.networking.interfacesRoutes'),
                content: (
                  <div className="space-y-6">
                    <DataTable
                      rows={network?.interfaces.items ?? []}
                      columns={ifaceColumns}
                      getRowId={r => r.name}
                      getRowLabel={r => r.name}
                      emptyTitle={translate(locale, 'xwhmServer.networking.hostNetworkInterfacesUnavailable')}
                    />
                    <section aria-labelledby="network-routes" className="space-y-4">
                      <h2 id="network-routes" className="text-[16px] leading-(--ds-lh-16) font-semibold text-text">
                        {translate(locale, 'xwhmServer.networking.activeRoutes')}
                      </h2>
                      <DataTable
                        rows={routes}
                        columns={routeColumns}
                        getRowId={r => `${r.family} ${r.destination} ${r.gateway ?? ''} ${r.device ?? ''} ${r.metric ?? ''}`}
                        getRowLabel={r => `${r.destination} ${r.gateway ?? ''} ${r.device ?? ''}`}
                        emptyTitle={translate(locale, 'xwhmServer.networking.noRoutesRead')}
                      />
                    </section>
                  </div>
                ),
              },
              {
                value: 'forwards',
                label: translate(locale, 'xwhmServer.networking.domainForwards'),
                content: (
                  <DataTable
                    rows={forwards.items}
                    columns={forwardColumns}
                    rowActions={forwardActions}
                    getRowId={r => r.domain}
                    getRowLabel={r => r.domain}
                    emptyTitle={translate(locale, 'xwhmServer.networking.noDomainForwards')}
                  />
                ),
              },
              { value: 'ddns', label: translate(locale, 'xwhmServer.networking.dynamicDns'), content: <DynamicDnsSection /> },
              {
                value: 'remote',
                label: translate(locale, 'xwhmServer.networking.remoteServiceIps'),
                content: (
                  <Card>
                    <CardHeader title={translate(locale, 'xwhmServer.networking.externalSmtpNameserverPeers')} />
                    <CardBody className="grid grid-cols-1 sm:grid-cols-2 gap-4">
                      <LiveFormNotice form={remoteForm} className="sm:col-span-2" />
                      <Field label={translate(locale, 'xwhmServer.networking.remoteSmtpIpsOnePer')}>
                        {({ id }) => (
                          <textarea id={id} rows={4} dir="ltr" value={remoteSmtp} onChange={(e) => setRemoteSmtp(e.target.value)} className="ds-input font-mono" />
                        )}
                      </Field>
                      <Field label={translate(locale, 'xwhmServer.networking.remoteNameserverIpsOnePer')}>
                        {({ id }) => (
                          <textarea id={id} rows={4} dir="ltr" value={remoteNs} onChange={(e) => setRemoteNs(e.target.value)} className="ds-input font-mono" />
                        )}
                      </Field>
                    </CardBody>
                    <CardFooter>
                      <Button variant="primary" loading={submitting} onClick={() => void handleSaveRemoteIps()}>
                        {t('common.save')}
                      </Button>
                    </CardFooter>
                  </Card>
                ),
              },
              { value: 'frp', label: translate(locale, 'xwhmServer.networking.tunnelsFrp'), content: <FrpTab /> },
            ]}
          />
          <StatStrip
            items={[
              {
                id: 'interfaces',
                label: translate(locale, 'xwhmServer.networking.networkInterfaces'),
                value: formatCount(network?.interfaces.items.length ?? 0, locale),
                badge: {
                  tone: network?.interfaces.state === 'read' ? 'ok' : 'warn',
                  label: network?.interfaces.state === 'read' ? t('states.verified') : t('states.hostGated'),
                },
              },
              {
                id: 'hostname',
                label: translate(locale, 'xwhmServer.networking.kernelHostname'),
                value: <Bdi>{network?.hostname.value ?? '—'}</Bdi>,
                badge: {
                  tone: network?.hostnameComparison === 'match' ? 'ok' : 'warn',
                  label: stateLabel(locale, network?.hostnameComparison ?? 'unverified'),
                },
              },
              {
                id: 'routes',
                label: translate(locale, 'xwhmServer.networking.activeRoutes'),
                value: formatCount(routes.length, locale),
              },
              {
                id: 'observedAt',
                label: translate(locale, 'xwhmServer.networking.observed'),
                value: <span data-ds-ts="true"><Bdi>{formatTimestamp(network?.observedAt, locale)}</Bdi></span>,
              },
            ]}
          />
        </>
      )}

      <Drawer
        open={forwardDrawer}
        onOpenChange={setForwardDrawer}
        title={translate(locale, 'xwhmServer.networking.addDomainForward')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setForwardDrawer(false)} disabled={submitting}>{t('common.cancel')}</Button>
            <Button variant="primary" loading={submitting} onClick={() => void handleAddForward()}>{t('common.add')}</Button>
          </>
        }
      >
        <div className="ds-form">
          <Field label={translate(locale, 'xwhmServer.networking.domainName')} required>
            {({ id }) => <Input id={id} technicalLtr value={fwdDomain} onChange={(e) => setFwdDomain(e.target.value)} placeholder="promo.example.com" />}
          </Field>
          <Field label={translate(locale, 'xwhmServer.networking.destinationUrl')} required>
            {({ id }) => <Input id={id} technicalLtr value={fwdUrl} onChange={(e) => setFwdUrl(e.target.value)} placeholder="https://example.com" />}
          </Field>
        </div>
      </Drawer>

      <ConfirmDialog
        open={removingForward !== null}
        onOpenChange={open => { if (!open) setRemovingForward(null) }}
        title={t('domainForwards.deleteTitle')}
        description={t('domainForwards.deleteEffect', { url: removingForward?.url ?? '' })}
        targetLabel={removingForward?.domain ?? ''}
        reversible={false}
        destructive
        confirmLabel={t('common.delete')}
        onConfirm={async () => {
          if (!removingForward) return
          try {
            await apiDelete(`/api/server/domain-forwards/${encodeURIComponent(removingForward.domain)}`, {
              expectedRevision: forwards.revision,
            })
            pushToast({ title: t('domainForwards.deleted'), description: removingForward.domain, tone: 'ok' })
          } finally {
            await loadAll()
          }
        }}
      />
    </div>
  )
}
