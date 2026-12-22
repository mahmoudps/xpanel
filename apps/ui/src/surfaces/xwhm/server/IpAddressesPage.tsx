import { Plus, RefreshCw, ShieldCheck, Trash2 } from 'lucide-react'
import { useMemo, useState } from 'react'
import {
  ActionMenu,
  Bdi,
  Button,
  Card,
  CardBody,
  CardHeader,
  ConfirmDialog,
  DataTable,
  Drawer,
  ErrorState,
  Field,
  Input,
  LiveReadState,
  PageHeader,
  Select,
  Skeleton,
  StatusBadge,
  Tabs,
  useToast,
  type DataTableColumn,
  type RowAction,
} from '../../../components/index.ts'
import { apiDelete, apiGet, apiPatch, apiPost, apiPut } from '../../../lib/api-client.ts'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { AccountAddresses } from './AccountAddresses.tsx'
import {
  extractErrorInfo,
  formatCount,
  usePageIdentity,
  type WorkspacePageProps,
} from './shared.tsx'
import { stateLabel } from '../../../lib/state-labels.ts'
import { translate } from '../../../lib/i18n.tsx'
import './messages.ts'

interface ServerIpEntry {
  readonly id: string
  readonly address: string
  readonly version: 4 | 6
  readonly prefixLength: number
  readonly interfaceName: string
  readonly role: 'shared' | 'dedicated' | 'mail'
  readonly isPrimary: boolean
  readonly reserved?: boolean
  readonly ptrHostname: string | null
  readonly notes: string
  readonly publicAddress?: string | null
}

interface Ipv6Range {
  readonly id: string
  readonly cidr: string
  readonly ownerKind: 'root' | 'reseller' | 'account'
  readonly ownerId: string | null
  readonly notes: string
}

interface ServerIpsOverviewResponse {
  readonly ipPool: readonly ServerIpEntry[]
  readonly ipv6Ranges: readonly Ipv6Range[]
  readonly aclLists: readonly { readonly name: string; readonly permissions?: readonly string[] }[]
  readonly remoteServiceIps: { readonly smtp: readonly string[]; readonly nameservers: readonly string[] }
}

interface IpUsageRow {
  readonly id: string
  readonly address: string
  readonly version: 4 | 6
  readonly role: string
  readonly isPrimary: boolean
  readonly reserved: boolean
  readonly binding: 'configured' | 'other-interface' | 'missing' | 'unverified'
  readonly accounts: readonly { readonly username: string }[]
  readonly trashedAccounts: readonly { readonly username: string }[]
  readonly domains: readonly { readonly name: string }[]
}

function bindingTone(binding: IpUsageRow['binding']): 'ok' | 'warn' | 'bad' | 'neutral' {
  if (binding === 'configured') return 'ok'
  if (binding === 'other-interface') return 'warn'
  if (binding === 'missing') return 'bad'
  return 'neutral'
}

export default function IpAddressesPage(props: WorkspacePageProps) {
  const { locale, t, pageTitle, breadcrumbs, capabilityState } = usePageIdentity(props)
  const { pushToast } = useToast()

  const { data, loading, error: loadError, reload: loadAll } = useLiveResource(async (signal) => {
    const ov = await apiGet<ServerIpsOverviewResponse>('/api/server/ips/overview', { signal })
    let usageRows: readonly IpUsageRow[]
    try {
      const usage = await apiGet<{ ips: readonly IpUsageRow[] }>('/api/ips/usage', { signal })
      usageRows = usage.ips
    } catch {
      usageRows = []
    }
    return { overview: ov, usageRows }
  })
  const overview = data?.overview ?? null
  const usageRows = useMemo(() => data?.usageRows ?? [], [data])
  const error = loadError ? extractErrorInfo(loadError, locale) : null

  const [addOpen, setAddOpen] = useState(false)
  const [address, setAddress] = useState('')
  const [prefixLength, setPrefixLength] = useState('24')
  const [interfaceName, setInterfaceName] = useState('eth0')
  const [role, setRole] = useState<'shared' | 'dedicated' | 'mail'>('shared')
  const [ptrHostname, setPtrHostname] = useState('')
  const [publicAddress, setPublicAddress] = useState('')
  const [notes, setNotes] = useState('')
  const [submitting, setSubmitting] = useState(false)
  const [natTarget, setNatTarget] = useState<ServerIpEntry | null>(null)
  const [natAddress, setNatAddress] = useState('')

  const [deleteTarget, setDeleteTarget] = useState<ServerIpEntry | null>(null)
  const [rangeCidr, setRangeCidr] = useState('')
  const [rangeTarget, setRangeTarget] = useState<Ipv6Range | null>(null)

  const natHint = translate(locale, 'xwhmServer.ipAddresses.whereWorldReachesAddressDns')

  const usageById = useMemo(() => new Map(usageRows.map(u => [u.id, u])), [usageRows])

  const handleAddIp = async () => {
    setSubmitting(true)
    try {
      const trimmed = address.trim()
      const version: 4 | 6 = trimmed.includes(':') ? 6 : 4
      await apiPost('/api/ips', {
        address: trimmed,
        version,
        prefixLength: Number(prefixLength) || (version === 6 ? 64 : 24),
        interfaceName: interfaceName.trim() || 'eth0',
        role,
        ptrHostname: ptrHostname.trim() || null,
        publicAddress: publicAddress.trim() || null,
        notes: notes.trim(),
      })
      setAddOpen(false)
      setAddress('')
      setPtrHostname('')
      setPublicAddress('')
      setNotes('')
      pushToast({ title: translate(locale, 'xwhmServer.ipAddresses.ipAddressAdded'), tone: 'ok' })
      await loadAll()
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      pushToast({ title: t('states.actionFailed', { action: t('xwhmServer.ipAddresses.addIpAddress') }), description: info.message, tone: 'bad' })
    } finally {
      setSubmitting(false)
    }
  }

  const handleRebuildPool = async () => {
    setSubmitting(true)
    try {
      const res = await apiPost<{ added: readonly ServerIpEntry[] }>('/api/ips/rebuild', {})
      pushToast({
        title: translate(locale, 'xwhmServer.ipAddresses.ipPoolRebuilt'),
        description: translate(locale, 'xwhmServer.ipAddresses.addedcountNewAddressesDiscovered', { addedCount: formatCount(res.added.length, locale) }),
        tone: 'ok',
      })
      await loadAll()
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      pushToast({ title: t('states.actionFailed', { action: t('xwhmServer.ipAddresses.rebuildIpPool') }), description: info.message, tone: 'warn' })
    } finally {
      setSubmitting(false)
    }
  }

  const handleToggleReserved = async (entry: ServerIpEntry) => {
    try {
      await apiPatch(`/api/ips/${entry.id}`, { reserved: !entry.reserved })
      pushToast({ title: translate(locale, 'xwhmServer.ipAddresses.ipReservationUpdated'), tone: 'ok' })
      await loadAll()
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      pushToast({ title: t('states.actionFailed', { action: t(entry.reserved ? 'xwhmServer.ipAddresses.unreserve' : 'xwhmServer.ipAddresses.markReserved') }), description: info.message, tone: 'bad' })
    }
  }

  const openNat = (entry: ServerIpEntry) => {
    setNatAddress(entry.publicAddress ?? '')
    setNatTarget(entry)
  }

  const handleSaveNat = async () => {
    if (!natTarget) return
    setSubmitting(true)
    try {
      await apiPatch(`/api/ips/${natTarget.id}`, { publicAddress: natAddress.trim() || null })
      setNatTarget(null)
      pushToast({ title: translate(locale, 'xwhmServer.ipAddresses.publicNatAddressSaved'), tone: 'ok' })
      await loadAll()
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      pushToast({ title: t('states.actionFailed', { action: t('xwhmServer.ipAddresses.setPublicNatAddress') }), description: info.message, tone: 'bad' })
    } finally {
      setSubmitting(false)
    }
  }

  const handleSaveRange = async () => {
    if (!overview || !rangeCidr.trim()) return
    setSubmitting(true)
    try {
      const added: Ipv6Range = { id: crypto.randomUUID(), cidr: rangeCidr.trim(), ownerKind: 'root', ownerId: null, notes: '' }
      await apiPut('/api/ips/ranges', { ranges: [...overview.ipv6Ranges, added] })
      setRangeCidr('')
      pushToast({ title: translate(locale, 'xwhmServer.ipAddresses.ipv6RangeSaved'), tone: 'ok' })
      await loadAll()
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      pushToast({ title: t('states.actionFailed', { action: t('xwhmServer.ipAddresses.addIpv6AllocationRange') }), description: info.message, tone: 'bad' })
    } finally {
      setSubmitting(false)
    }
  }

  const poolColumns = useMemo<DataTableColumn<ServerIpEntry>[]>(() => [
    {
      id: 'address',
      header: translate(locale, 'xwhmServer.ipAddresses.ipAddress'),
      cell: row => (
        <div className="space-y-0.5">
          <div className="font-mono font-semibold text-text">
            <Bdi>{row.address}/{row.prefixLength}</Bdi>
          </div>
          <div className="text-[12px] text-muted font-mono">
            <Bdi>{row.interfaceName}{row.ptrHostname ? ` · ${row.ptrHostname}` : ''}</Bdi>
          </div>
          {row.publicAddress && (
            <div className="text-[12px] text-text-2">
              {translate(locale, 'xwhmServer.ipAddresses.publicNat')}: <Bdi className="font-mono">{row.publicAddress}</Bdi>
            </div>
          )}
        </div>
      ),
      sortValue: row => row.address,
      mobileRole: 'primary',
    },
    {
      id: 'role',
      header: translate(locale, 'xwhmServer.common.role'),
      cell: row => (
        <div className="flex flex-wrap items-center gap-1.5">
          <StatusBadge tone={row.isPrimary ? 'ok' : 'info'} label={row.isPrimary ? `${stateLabel(locale, row.role)} (${translate(locale, 'xwhmServer.ipAddresses.primary')})` : stateLabel(locale, row.role)} />
          {row.reserved && <StatusBadge tone="warn" label={translate(locale, 'xwhmServer.ipAddresses.reserved')} />}
        </div>
      ),
      mobileRole: 'secondary',
    },
    {
      id: 'binding',
      header: translate(locale, 'xwhmServer.ipAddresses.hostBinding'),
      cell: row => {
        const usage = usageById.get(row.id)
        const binding = usage?.binding ?? 'unverified'
        return (
          <div className="flex flex-wrap items-center gap-2 max-sm:justify-end">
            <StatusBadge tone={bindingTone(binding)} label={stateLabel(locale, binding)} />
            {usage && (
              <span className="text-[12px] text-muted tabular-nums">
                {translate(locale, 'xwhmServer.common.accounts')}: {formatCount(usage.accounts.length, locale)}
                {usage.trashedAccounts.length > 0 && (
                  <> · {translate(locale, 'xwhmServer.ipAddresses.trashedAccounts', { count: formatCount(usage.trashedAccounts.length, locale) })}</>
                )}
              </span>
            )}
          </div>
        )
      },
      mobileRole: 'metric',
    },
  ], [locale, usageById])

  const poolActions: readonly RowAction<ServerIpEntry>[] = [
    {
      id: 'menu',
      action: row => (
        <ActionMenu
          items={[
            {
              id: 'reserve',
              label: row.reserved ? translate(locale, 'xwhmServer.ipAddresses.unreserve') : translate(locale, 'xwhmServer.ipAddresses.markReserved'),
              onSelect: () => {
                void handleToggleReserved(row)
              },
            },
            {
              id: 'nat',
              label: translate(locale, 'xwhmServer.ipAddresses.setPublicNatAddress'),
              onSelect: () => openNat(row),
            },
            {
              id: 'delete',
              label: t('common.delete'),
              icon: <Trash2 className="size-4" />,
              destructive: true,
              disabled: row.isPrimary,
              onSelect: () => setDeleteTarget(row),
            },
          ]}
        />
      ),
    },
  ]

  const ipv6Columns = useMemo<DataTableColumn<Ipv6Range>[]>(() => [
    {
      id: 'cidr',
      header: translate(locale, 'xwhmServer.ipAddresses.ipv6CidrRange'),
      cell: row => <span className="font-mono font-medium"><Bdi>{row.cidr}</Bdi></span>,
      mobileRole: 'primary',
    },
    {
      id: 'notes',
      header: translate(locale, 'xwhmServer.ipAddresses.notes'),
      cell: row => <span className="text-text-2">{row.notes || '—'}</span>,
      mobileRole: 'secondary',
    },
  ], [locale])

  const rangeActions: readonly RowAction<Ipv6Range>[] = [
    {
      id: 'menu',
      action: row => (
        <ActionMenu
          items={[{
            id: 'delete',
            label: t('common.delete'),
            icon: <Trash2 className="size-4" />,
            destructive: true,
            onSelect: () => setRangeTarget(row),
          }]}
        />
      ),
    },
  ]

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state={capabilityState} />}
        primaryAction={{
          label: translate(locale, 'xwhmServer.ipAddresses.addIpAddress'),
          icon: <Plus className="size-4" />,
          disabled: loading,
          onClick: () => setAddOpen(true),
        }}
        secondaryActions={[
          {
            id: 'rebuild',
            label: translate(locale, 'xwhmServer.ipAddresses.rebuildIpPool'),
            icon: <ShieldCheck className="size-4" />,
            onSelect: () => {
              void handleRebuildPool()
            },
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
        <Skeleton heightClass="h-64" />
      ) : (
        <Tabs
          defaultValue="pool"
          items={[
            {
              value: 'pool',
              label: `${translate(locale, 'xwhmServer.ipAddresses.ipPool')} (${formatCount(overview?.ipPool.length ?? 0, locale)})`,
              content: (
                <DataTable
                  rows={overview?.ipPool ?? []}
                  columns={poolColumns}
                  rowActions={poolActions}
                  getRowId={r => r.id}
                  getRowLabel={r => r.address}
                  searchMatcher={(r, q) =>
                    r.address.toLowerCase().includes(q)
                    || r.interfaceName.toLowerCase().includes(q)
                    || (r.ptrHostname?.toLowerCase().includes(q) ?? false)
                  }
                  emptyTitle={translate(locale, 'xwhmServer.ipAddresses.noIpAddressesPool')}
                />
              ),
            },
            {
              value: 'accounts',
              label: translate(locale, 'xwhmServer.common.accounts'),
              content: <AccountAddresses pool={overview?.ipPool ?? []} ranges={overview?.ipv6Ranges ?? []} onChanged={loadAll} />,
            },
            {
              value: 'ipv6',
              label: `${translate(locale, 'xwhmServer.ipAddresses.ipv6Ranges')} (${formatCount(overview?.ipv6Ranges.length ?? 0, locale)})`,
              content: (
                <div className="space-y-6">
                  <Card>
                    <CardHeader title={translate(locale, 'xwhmServer.ipAddresses.addIpv6AllocationRange')} />
                    <CardBody className="flex flex-wrap items-end gap-3">
                      <div className="flex-1 min-w-[240px]">
                        <Field label="CIDR">
                          {({ id }) => <Input id={id} technicalLtr value={rangeCidr} onChange={(e) => setRangeCidr(e.target.value)} placeholder="2001:db8:1::/64" />}
                        </Field>
                      </div>
                      <Button variant="primary" loading={submitting} disabled={!rangeCidr.trim()} onClick={() => void handleSaveRange()}>
                        {t('common.add')}
                      </Button>
                    </CardBody>
                  </Card>

                  <DataTable
                    rows={overview?.ipv6Ranges ?? []}
                    columns={ipv6Columns}
                    rowActions={rangeActions}
                    getRowId={r => r.id}
                    getRowLabel={r => r.cidr}
                    searchable={false}
                    emptyTitle={translate(locale, 'xwhmServer.ipAddresses.noIpv6RangesConfigured')}
                  />
                </div>
              ),
            },
            {
              value: 'acl',
              label: `${translate(locale, 'xwhmServer.ipAddresses.resellerAclLists')} (${formatCount(overview?.aclLists.length ?? 0, locale)})`,
              content: (
                <Card>
                  <CardHeader title={translate(locale, 'xwhmServer.ipAddresses.registeredAclProfiles')} />
                  <CardBody className="grid grid-cols-1 gap-4 sm:grid-cols-2 @min-[60rem]/page:grid-cols-3">
                    {(overview?.aclLists ?? []).length === 0 ? (
                      <p className="col-span-full text-[13px] text-muted">{translate(locale, 'xwhmServer.ipAddresses.noResellerAclListsSaved')}</p>
                    ) : (
                      overview?.aclLists.map(acl => (
                        <div key={acl.name} className="rounded-control border border-line p-3 flex items-center justify-between gap-2">
                          <span className="font-semibold text-text">{acl.name}</span>
                          <StatusBadge tone="info" label={translate(locale, 'xwhmServer.ipAddresses.permissionscountPerms', { permissionsCount: formatCount(acl.permissions?.length ?? 0, locale) })} />
                        </div>
                      ))
                    )}
                  </CardBody>
                </Card>
              ),
            },
          ]}
        />
      )}

      <Drawer
        open={addOpen}
        onOpenChange={setAddOpen}
        title={translate(locale, 'xwhmServer.ipAddresses.addIpAddress')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setAddOpen(false)} disabled={submitting}>{t('common.cancel')}</Button>
            <Button variant="primary" loading={submitting} disabled={!address.trim()} onClick={() => void handleAddIp()}>{t('common.add')}</Button>
          </>
        }
      >
        <div className="ds-form">
          <Field label={translate(locale, 'xwhmServer.ipAddresses.ipv4Ipv6Address')} required>
            {({ id }) => <Input id={id} technicalLtr value={address} onChange={(e) => setAddress(e.target.value)} placeholder="192.0.2.10" />}
          </Field>
          <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
            <Field label={translate(locale, 'xwhmServer.ipAddresses.prefixLength')}>
              {({ id }) => <Input id={id} type="number" technicalLtr value={prefixLength} onChange={(e) => setPrefixLength(e.target.value)} />}
            </Field>
            <Field label={translate(locale, 'xwhmServer.common.interface')}>
              {({ id }) => <Input id={id} technicalLtr value={interfaceName} onChange={(e) => setInterfaceName(e.target.value)} />}
            </Field>
          </div>
          <Field label={translate(locale, 'xwhmServer.common.role')}>
            {({ id }) => (
              <Select
                id={id}
                value={role}
                onValueChange={(v) => setRole(v as typeof role)}
                options={[
                  { value: 'shared', label: stateLabel(locale, 'shared') },
                  { value: 'dedicated', label: stateLabel(locale, 'dedicated') },
                  { value: 'mail', label: stateLabel(locale, 'mail') },
                ]}
              />
            )}
          </Field>
          <Field label={translate(locale, 'xwhmServer.ipAddresses.ptrHostnameOptional')}>
            {({ id }) => <Input id={id} technicalLtr value={ptrHostname} onChange={(e) => setPtrHostname(e.target.value)} />}
          </Field>
          <Field label={translate(locale, 'xwhmServer.ipAddresses.publicAddressBehindNatOptional')} hint={natHint}>
            {({ id, describedBy }) => <Input id={id} aria-describedby={describedBy} technicalLtr value={publicAddress} onChange={(e) => setPublicAddress(e.target.value)} placeholder="203.0.113.10" />}
          </Field>
          <Field label={translate(locale, 'xwhmServer.ipAddresses.notes')}>
            {({ id }) => <Input id={id} value={notes} onChange={(e) => setNotes(e.target.value)} />}
          </Field>
        </div>
      </Drawer>

      <Drawer
        open={Boolean(natTarget)}
        onOpenChange={(open) => {
          if (!open) setNatTarget(null)
        }}
        title={translate(locale, 'xwhmServer.ipAddresses.publicNatAddress')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setNatTarget(null)} disabled={submitting}>{t('common.cancel')}</Button>
            <Button variant="primary" loading={submitting} onClick={() => void handleSaveNat()}>{t('common.save')}</Button>
          </>
        }
      >
        <div className="ds-form">
          <Field label={translate(locale, 'xwhmServer.ipAddresses.localAddress')}>
            {({ id }) => <Input id={id} technicalLtr readOnly value={natTarget?.address ?? ''} />}
          </Field>
          <Field label={translate(locale, 'xwhmServer.ipAddresses.publicAddress')} hint={natHint}>
            {({ id, describedBy }) => <Input id={id} aria-describedby={describedBy} technicalLtr value={natAddress} onChange={(e) => setNatAddress(e.target.value)} placeholder="203.0.113.10" />}
          </Field>
        </div>
      </Drawer>

      <ConfirmDialog
        reversible={false}
        open={Boolean(deleteTarget)}
        onOpenChange={(open) => {
          if (!open) setDeleteTarget(null)
        }}
        title={translate(locale, 'xwhmServer.ipAddresses.removeIpAddress')}
        description={translate(locale, 'xwhmServer.ipAddresses.addressLeavesPoolServerSettings')}
        targetLabel={deleteTarget?.address ?? ''}
        destructive
        confirmLabel={t('common.delete')}
        onConfirm={async () => {
          if (!deleteTarget) return
          await apiDelete(`/api/ips/${deleteTarget.id}`)
          pushToast({ title: translate(locale, 'xwhmServer.ipAddresses.ipAddressDeleted'), tone: 'ok' })
          await loadAll()
        }}
      />

      <ConfirmDialog
        reversible
        open={Boolean(rangeTarget)}
        onOpenChange={(open) => {
          if (!open) setRangeTarget(null)
        }}
        title={translate(locale, 'xwhmServer.ipAddresses.removeIpv6Range')}
        description={translate(locale, 'xwhmServer.ipAddresses.newAddressesNoLongerTaken')}
        targetLabel={rangeTarget?.cidr ?? ''}
        destructive
        confirmLabel={t('common.delete')}
        onConfirm={async () => {
          if (!overview || !rangeTarget) return
          await apiPut('/api/ips/ranges', { ranges: overview.ipv6Ranges.filter(range => range.id !== rangeTarget.id) })
          pushToast({ title: translate(locale, 'xwhmServer.ipAddresses.ipv6RangeRemoved'), tone: 'ok' })
          await loadAll()
        }}
      />
    </div>
  )
}
