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
} from '../../../components/index.ts'
import { apiDelete, apiGet, apiPatch, apiPost, apiPut } from '../../../lib/api-client.ts'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { AccountAddresses } from './AccountAddresses.tsx'
import {
  bi,
  extractErrorInfo,
  formatCount,
  usePageIdentity,
  type WorkspacePageProps,
} from './shared.tsx'
import { stateLabel } from '../../../lib/state-labels.ts'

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

  const natHint = bi(
    locale,
    'Where the world reaches this address. DNS zones and AutoSSL publish it in place of the local one. Leave empty when the server is not behind NAT.',
    'العنوان الذي يصل منه الناس إلى هذا العنوان. تنشره مناطق DNS وAutoSSL بدل العنوان المحلي. اتركه فارغًا إن لم يكن الخادم خلف NAT.',
  )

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
      pushToast({ title: bi(locale, 'IP address added', 'تمت إضافة عنوان IP'), tone: 'ok' })
      await loadAll()
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      pushToast({ title: t('states.errorDefaultTitle'), description: info.message, tone: 'bad' })
    } finally {
      setSubmitting(false)
    }
  }

  const handleRebuildPool = async () => {
    setSubmitting(true)
    try {
      const res = await apiPost<{ added: readonly ServerIpEntry[] }>('/api/ips/rebuild', {})
      pushToast({
        title: bi(locale, 'IP pool rebuilt', 'تمت إعادة بناء مجمع IP'),
        description: bi(locale, `${formatCount(res.added.length, locale)} new addresses discovered`, `تم اكتشاف ${formatCount(res.added.length, locale)} عنواناً جديداً`),
        tone: 'ok',
      })
      await loadAll()
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      pushToast({ title: t('states.errorDefaultTitle'), description: info.message, tone: 'warn' })
    } finally {
      setSubmitting(false)
    }
  }

  const handleToggleReserved = async (entry: ServerIpEntry) => {
    try {
      await apiPatch(`/api/ips/${entry.id}`, { reserved: !entry.reserved })
      pushToast({ title: bi(locale, 'IP reservation updated', 'تم تحديث حالة الحجز'), tone: 'ok' })
      await loadAll()
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      pushToast({ title: t('states.errorDefaultTitle'), description: info.message, tone: 'bad' })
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
      pushToast({ title: bi(locale, 'Public NAT address saved', 'تم حفظ العنوان العام خلف NAT'), tone: 'ok' })
      await loadAll()
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      pushToast({ title: t('states.errorDefaultTitle'), description: info.message, tone: 'bad' })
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
      pushToast({ title: bi(locale, 'IPv6 range saved', 'تم حفظ نطاق IPv6'), tone: 'ok' })
      await loadAll()
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      pushToast({ title: t('states.errorDefaultTitle'), description: info.message, tone: 'bad' })
    } finally {
      setSubmitting(false)
    }
  }

  const poolColumns = useMemo<DataTableColumn<ServerIpEntry>[]>(() => [
    {
      id: 'address',
      header: bi(locale, 'IP address', 'عنوان IP'),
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
              {bi(locale, 'Public (NAT)', 'العنوان العام (NAT)')}: <Bdi className="font-mono">{row.publicAddress}</Bdi>
            </div>
          )}
        </div>
      ),
      sortValue: row => row.address,
      mobileRole: 'primary',
    },
    {
      id: 'role',
      header: bi(locale, 'Role', 'الدور'),
      cell: row => (
        <div className="flex flex-wrap items-center gap-1.5">
          <StatusBadge tone={row.isPrimary ? 'ok' : 'info'} label={row.isPrimary ? `${stateLabel(locale, row.role)} (${bi(locale, 'primary', 'أساسي')})` : stateLabel(locale, row.role)} />
          {row.reserved && <StatusBadge tone="warn" label={bi(locale, 'Reserved', 'محجوز')} />}
        </div>
      ),
      mobileRole: 'secondary',
    },
    {
      id: 'binding',
      header: bi(locale, 'Host binding', 'الربط على الخادم'),
      cell: row => {
        const usage = usageById.get(row.id)
        const binding = usage?.binding ?? 'unverified'
        return (
          <div className="flex items-center gap-2">
            <StatusBadge tone={bindingTone(binding)} label={stateLabel(locale, binding)} />
            {usage && (
              <span className="text-[12px] text-muted tabular-nums">
                {bi(locale, 'Accounts', 'الحسابات')}: {formatCount(usage.accounts.length, locale)}
              </span>
            )}
          </div>
        )
      },
      mobileRole: 'metric',
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: row => (
        <ActionMenu
          items={[
            {
              id: 'reserve',
              label: row.reserved ? bi(locale, 'Unreserve', 'إلغاء الحجز') : bi(locale, 'Mark reserved', 'تحديد كمحجوز'),
              onSelect: () => {
                void handleToggleReserved(row)
              },
            },
            {
              id: 'nat',
              label: bi(locale, 'Set public NAT address', 'تعيين العنوان العام خلف NAT'),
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
  ], [locale, t, usageById])

  const ipv6Columns = useMemo<DataTableColumn<Ipv6Range>[]>(() => [
    {
      id: 'cidr',
      header: bi(locale, 'IPv6 CIDR range', 'نطاق IPv6 CIDR'),
      cell: row => <span className="font-mono font-medium"><Bdi>{row.cidr}</Bdi></span>,
      mobileRole: 'primary',
    },
    {
      id: 'notes',
      header: bi(locale, 'Notes', 'ملاحظات'),
      cell: row => <span className="text-text-2">{row.notes || '—'}</span>,
      mobileRole: 'secondary',
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: row => (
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
  ], [locale, t])

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state={capabilityState} />}
        primaryAction={{
          label: bi(locale, 'Add IP address', 'إضافة عنوان IP'),
          icon: <Plus className="size-4" />,
          disabled: loading,
          onClick: () => setAddOpen(true),
        }}
        secondaryActions={[
          {
            id: 'rebuild',
            label: bi(locale, 'Rebuild IP pool', 'إعادة بناء المجمع'),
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
              label: `${bi(locale, 'IP pool', 'مجمع IP')} (${formatCount(overview?.ipPool.length ?? 0, locale)})`,
              content: (
                <DataTable
                  rows={overview?.ipPool ?? []}
                  columns={poolColumns}
                  getRowId={r => r.id}
                  getRowLabel={r => r.address}
                  searchMatcher={(r, q) =>
                    r.address.toLowerCase().includes(q)
                    || r.interfaceName.toLowerCase().includes(q)
                    || (r.ptrHostname?.toLowerCase().includes(q) ?? false)
                  }
                  emptyTitle={bi(locale, 'No IP addresses in pool', 'لا توجد عناوين IP في المجمع')}
                />
              ),
            },
            {
              value: 'accounts',
              label: bi(locale, 'Accounts', 'الحسابات'),
              content: <AccountAddresses pool={overview?.ipPool ?? []} ranges={overview?.ipv6Ranges ?? []} onChanged={loadAll} />,
            },
            {
              value: 'ipv6',
              label: `${bi(locale, 'IPv6 ranges', 'نطاقات IPv6')} (${formatCount(overview?.ipv6Ranges.length ?? 0, locale)})`,
              content: (
                <div className="space-y-4">
                  <Card>
                    <CardHeader title={bi(locale, 'Add IPv6 allocation range', 'إضافة نطاق تخصيص IPv6')} />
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
                    getRowId={r => r.id}
                    getRowLabel={r => r.cidr}
                    searchable={false}
                    emptyTitle={bi(locale, 'No IPv6 ranges configured', 'لا توجد نطاقات IPv6 مهيأة')}
                  />
                </div>
              ),
            },
            {
              value: 'acl',
              label: `${bi(locale, 'Reseller ACL lists', 'قوائم ACL للموزعين')} (${formatCount(overview?.aclLists.length ?? 0, locale)})`,
              content: (
                <Card>
                  <CardHeader title={bi(locale, 'Registered ACL profiles', 'ملفات ACL المسجلة')} />
                  <CardBody className="space-y-2">
                    {(overview?.aclLists ?? []).length === 0 ? (
                      <p className="text-[13px] text-muted">{bi(locale, 'No reseller ACL lists saved.', 'لا توجد قوائم ACL محفوظة.')}</p>
                    ) : (
                      overview?.aclLists.map(acl => (
                        <div key={acl.name} className="rounded-control border border-line p-3 flex items-center justify-between gap-2">
                          <span className="font-semibold text-text">{acl.name}</span>
                          <StatusBadge tone="info" label={bi(locale, `${formatCount(acl.permissions?.length ?? 0, locale)} perms`, `الصلاحيات: ${formatCount(acl.permissions?.length ?? 0, locale)}`)} />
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
        title={bi(locale, 'Add IP address', 'إضافة عنوان IP')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setAddOpen(false)} disabled={submitting}>{t('common.cancel')}</Button>
            <Button variant="primary" loading={submitting} disabled={!address.trim()} onClick={() => void handleAddIp()}>{t('common.add')}</Button>
          </>
        }
      >
        <div className="ds-form">
          <Field label={bi(locale, 'IPv4 or IPv6 address', 'عنوان IPv4 أو IPv6')} required>
            {({ id }) => <Input id={id} technicalLtr value={address} onChange={(e) => setAddress(e.target.value)} placeholder="192.0.2.10" />}
          </Field>
          <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
            <Field label={bi(locale, 'Prefix length', 'طول البادئة')}>
              {({ id }) => <Input id={id} type="number" technicalLtr value={prefixLength} onChange={(e) => setPrefixLength(e.target.value)} />}
            </Field>
            <Field label={bi(locale, 'Interface', 'الواجهة')}>
              {({ id }) => <Input id={id} technicalLtr value={interfaceName} onChange={(e) => setInterfaceName(e.target.value)} />}
            </Field>
          </div>
          <Field label={bi(locale, 'Role', 'الدور')}>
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
          <Field label={bi(locale, 'PTR hostname (optional)', 'اسم PTR (اختياري)')}>
            {({ id }) => <Input id={id} technicalLtr value={ptrHostname} onChange={(e) => setPtrHostname(e.target.value)} />}
          </Field>
          <Field label={bi(locale, 'Public address behind NAT (optional)', 'العنوان العام خلف NAT (اختياري)')} hint={natHint}>
            {({ id, describedBy }) => <Input id={id} aria-describedby={describedBy} technicalLtr value={publicAddress} onChange={(e) => setPublicAddress(e.target.value)} placeholder="203.0.113.10" />}
          </Field>
          <Field label={bi(locale, 'Notes', 'ملاحظات')}>
            {({ id }) => <Input id={id} value={notes} onChange={(e) => setNotes(e.target.value)} />}
          </Field>
        </div>
      </Drawer>

      <Drawer
        open={Boolean(natTarget)}
        onOpenChange={(open) => {
          if (!open) setNatTarget(null)
        }}
        title={bi(locale, 'Public NAT address', 'العنوان العام خلف NAT')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setNatTarget(null)} disabled={submitting}>{t('common.cancel')}</Button>
            <Button variant="primary" loading={submitting} onClick={() => void handleSaveNat()}>{t('common.save')}</Button>
          </>
        }
      >
        <div className="ds-form">
          <Field label={bi(locale, 'Local address', 'العنوان المحلي')}>
            {({ id }) => <Input id={id} technicalLtr readOnly value={natTarget?.address ?? ''} />}
          </Field>
          <Field label={bi(locale, 'Public address', 'العنوان العام')} hint={natHint}>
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
        title={bi(locale, 'Remove IP address', 'حذف عنوان IP')}
        description={bi(locale, 'The address leaves the pool and the server settings are applied again. Sites can no longer use it. This cannot be undone, but you can add it again.', 'يخرج العنوان من المجمع وتُطبَّق إعدادات الخادم من جديد، ولن تستخدمه المواقع. لا يمكن التراجع، لكن يمكنك إضافته من جديد.')}
        targetLabel={deleteTarget?.address ?? ''}
        destructive
        confirmLabel={t('common.delete')}
        onConfirm={async () => {
          if (!deleteTarget) return
          await apiDelete(`/api/ips/${deleteTarget.id}`)
          pushToast({ title: bi(locale, 'IP address deleted', 'تم حذف عنوان IP'), tone: 'ok' })
          await loadAll()
        }}
      />

      <ConfirmDialog
        reversible
        open={Boolean(rangeTarget)}
        onOpenChange={(open) => {
          if (!open) setRangeTarget(null)
        }}
        title={bi(locale, 'Remove IPv6 range', 'حذف نطاق IPv6')}
        description={bi(locale, 'New addresses are no longer taken from this range. Addresses already assigned stay in the pool. You can add the range again.', 'لن تُؤخذ عناوين جديدة من هذا النطاق، وتبقى العناوين المخصصة سابقًا في المجمع. يمكنك إضافة النطاق من جديد.')}
        targetLabel={rangeTarget?.cidr ?? ''}
        destructive
        confirmLabel={t('common.delete')}
        onConfirm={async () => {
          if (!overview || !rangeTarget) return
          await apiPut('/api/ips/ranges', { ranges: overview.ipv6Ranges.filter(range => range.id !== rangeTarget.id) })
          pushToast({ title: bi(locale, 'IPv6 range removed', 'تم حذف نطاق IPv6'), tone: 'ok' })
          await loadAll()
        }}
      />
    </div>
  )
}
