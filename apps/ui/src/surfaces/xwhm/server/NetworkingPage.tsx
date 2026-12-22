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
} from '../../../components/index.ts'
import { apiDelete, apiGet, apiPost, apiPut } from '../../../lib/api-client.ts'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import { DynamicDnsSection } from './DynamicDnsSection.tsx'
import {
  bi,
  extractErrorInfo,
  formatCount,
  formatTimestamp,
  parseCommaOrLineList,
  usePageIdentity,
  type WorkspacePageProps,
} from './shared.tsx'
import { FrpTab } from './FrpTab.tsx'
import { stateLabel } from '../../../lib/state-labels.ts'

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
  readonly routes4: {
    readonly items: readonly { readonly destination: string; readonly gateway: string | null; readonly device: string | null; readonly metric: number | null }[]
  }
  readonly routes6: {
    readonly items: readonly { readonly destination: string; readonly gateway: string | null; readonly device: string | null; readonly metric: number | null }[]
  }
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
        title: bi(locale, 'Remote service IPs saved', 'تم حفظ عناوين الخدمات البعيدة'),
        ...(res.dns.state === 'applied'
          ? { tone: 'ok' as const }
          : {
              tone: 'warn' as const,
              description: bi(
                locale,
                'PowerDNS does not let these nameservers transfer zones yet.',
                'لا يسمح PowerDNS لخوادم الأسماء هذه بنقل المناطق بعد.',
              ),
            }),
      })
      await loadAll()
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      pushToast({ title: t('states.errorDefaultTitle'), description: info.message, tone: 'bad' })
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
      pushToast({ title: bi(locale, 'Domain forward created', 'تم إنشاء توجيه النطاق'), tone: 'ok' })
      await loadAll()
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      pushToast({ title: t('states.errorDefaultTitle'), description: info.message, tone: 'bad' })
    } finally {
      setSubmitting(false)
    }
  }

  const ifaceColumns = useMemo<DataTableColumn<NetworkObservationResponse['interfaces']['items'][number]>[]>(() => [
    {
      id: 'name',
      header: bi(locale, 'Interface', 'الواجهة'),
      cell: row => <span className="font-mono font-semibold"><Bdi>{row.name}</Bdi></span>,
      mobileRole: 'primary',
    },
    {
      id: 'addresses',
      header: bi(locale, 'Addresses', 'العناوين'),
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

  const forwardColumns = useMemo<DataTableColumn<DomainForwardRow>[]>(() => [
    {
      id: 'domain',
      header: bi(locale, 'Domain', 'النطاق'),
      cell: row => <span className="font-mono font-medium"><Bdi>{row.domain}</Bdi></span>,
      mobileRole: 'primary',
    },
    {
      id: 'url',
      header: bi(locale, 'Target URL', 'الرابط المستهدف'),
      cell: row => <span className="font-mono text-[13px] text-text-2"><Bdi>{row.url}</Bdi></span>,
      mobileRole: 'secondary',
    },
    {
      id: 'ip',
      header: 'IP',
      cell: row => <span className="font-mono"><Bdi>{row.ip}</Bdi></span>,
      mobileRole: 'metric',
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: row => (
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
  ], [locale, t])

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state={capabilityState} />}
        primaryAction={{
          label: bi(locale, 'Save remote IPs', 'حفظ العناوين البعيدة'),
          icon: <Save className="size-4" />,
          disabled: loading || submitting,
          onClick: () => {
            void handleSaveRemoteIps()
          },
        }}
        secondaryActions={[
          {
            id: 'add-forward',
            label: bi(locale, 'Add domain forward', 'إضافة توجيه نطاق'),
            icon: <Plus className="size-4" />,
            onSelect: () => setForwardDrawer(true),
          },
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
            defaultValue="interfaces"
            items={[
              {
                value: 'interfaces',
                label: bi(locale, 'Interfaces & Routes', 'الواجهات والمسارات'),
                content: (
                  <DataTable
                    rows={network?.interfaces.items ?? []}
                    columns={ifaceColumns}
                    getRowId={r => r.name}
                    getRowLabel={r => r.name}
                    emptyTitle={bi(locale, 'Host network interfaces unavailable', 'واجهات الشبكة غير متاحة')}
                  />
                ),
              },
              {
                value: 'forwards',
                label: bi(locale, 'Domain forwards', 'توجيهات النطاقات'),
                content: (
                  <DataTable
                    rows={forwards.items}
                    columns={forwardColumns}
                    getRowId={r => r.domain}
                    getRowLabel={r => r.domain}
                    emptyTitle={bi(locale, 'No domain forwards', 'لا توجد توجيهات نطاقات')}
                  />
                ),
              },
              { value: 'ddns', label: bi(locale, 'Dynamic DNS', 'DNS الديناميكي'), content: <DynamicDnsSection /> },
              {
                value: 'remote',
                label: bi(locale, 'Remote service IPs', 'عناوين الخدمات البعيدة'),
                content: (
                  <Card>
                    <CardHeader title={bi(locale, 'External SMTP & nameserver peers', 'خوادم البريد والأسماء الخارجية')} />
                    <CardBody className="grid grid-cols-1 sm:grid-cols-2 gap-4">
                      <LiveFormNotice form={remoteForm} className="sm:col-span-2" />
                      <Field label={bi(locale, 'Remote SMTP IPs (one per line)', 'عناوين SMTP البعيدة')}>
                        {({ id }) => (
                          <textarea id={id} rows={4} dir="ltr" value={remoteSmtp} onChange={(e) => setRemoteSmtp(e.target.value)} className="ds-input font-mono" />
                        )}
                      </Field>
                      <Field label={bi(locale, 'Remote nameserver IPs (one per line)', 'عناوين خوادم الأسماء البعيدة')}>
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
              { value: 'frp', label: bi(locale, 'Tunnels (frp)', 'الأنفاق (frp)'), content: <FrpTab /> },
            ]}
          />
          <StatStrip
            items={[
              {
                id: 'interfaces',
                label: bi(locale, 'Network interfaces', 'واجهات الشبكة'),
                value: formatCount(network?.interfaces.items.length ?? 0, locale),
                badge: {
                  tone: network?.interfaces.state === 'read' ? 'ok' : 'warn',
                  label: network?.interfaces.state === 'read' ? t('states.verified') : t('states.hostGated'),
                },
              },
              {
                id: 'hostname',
                label: bi(locale, 'Kernel hostname', 'اسم مضيف النواة'),
                value: <Bdi>{network?.hostname.value ?? '—'}</Bdi>,
                badge: {
                  tone: network?.hostnameComparison === 'match' ? 'ok' : 'warn',
                  label: stateLabel(locale, network?.hostnameComparison ?? 'unverified'),
                },
              },
              {
                id: 'routes',
                label: bi(locale, 'Active routes', 'المسارات النشطة'),
                value: formatCount((network?.routes4.items.length ?? 0) + (network?.routes6.items.length ?? 0), locale),
              },
              {
                id: 'observedAt',
                label: bi(locale, 'Observed', 'آخر قراءة'),
                value: <span data-ds-ts="true" className="text-[16px]"><Bdi>{formatTimestamp(network?.observedAt, locale)}</Bdi></span>,
              },
            ]}
          />
        </>
      )}

      <Drawer
        open={forwardDrawer}
        onOpenChange={setForwardDrawer}
        title={bi(locale, 'Add domain forward', 'إضافة توجيه نطاق')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setForwardDrawer(false)} disabled={submitting}>{t('common.cancel')}</Button>
            <Button variant="primary" loading={submitting} onClick={() => void handleAddForward()}>{t('common.add')}</Button>
          </>
        }
      >
        <div className="ds-form">
          <Field label={bi(locale, 'Domain name', 'اسم النطاق')} required>
            {({ id }) => <Input id={id} technicalLtr value={fwdDomain} onChange={(e) => setFwdDomain(e.target.value)} placeholder="promo.example.com" />}
          </Field>
          <Field label={bi(locale, 'Destination URL', 'الرابط المستهدف')} required>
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
