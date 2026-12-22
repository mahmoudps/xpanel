import { Copy, KeyRound, Plus, RefreshCw, RotateCw, Trash2 } from 'lucide-react'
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
import { StatusBadge, type StatusTone } from '../../../components/StatusBadge.tsx'
import { Switch } from '../../../components/Switch.tsx'
import { Tabs, type TabItem } from '../../../components/Tabs.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { apiDelete, apiGet, apiPost, apiPut } from '../../../lib/api-client.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import {
  bi,
  buildBreadcrumbs,
  extractErrorMessage,
  formatTimestamp,
  type WorkspacePageProps,
} from './shared.tsx'
import { CompareZones } from './CompareZones.tsx'

interface ClusterMember {
  readonly name: string
  readonly address: string
  readonly port: number
  readonly pin: string
  readonly role: 'synchronize' | 'write-only' | 'standalone'
  readonly createdAt: string
  readonly runtime?: {
    readonly state?: string
    readonly failures?: number
    readonly lastCheckAt?: string | null
    readonly pending?: boolean
  } | null
}

interface InboundPeer {
  readonly name: string
  readonly address: string
  readonly hint: string
  readonly createdAt: string
}

interface ClusterConflict {
  readonly member?: string
  readonly zone?: string
  readonly state?: string
  readonly reason?: string
  readonly serial?: number | null
  readonly observedAt?: string
}

interface DnsClusterResponse {
  readonly state: 'default' | 'saved' | 'invalid'
  readonly revision: string
  readonly enabled: boolean
  readonly failureThreshold: number | null
  readonly updatedAt?: string | null
  readonly members: readonly ClusterMember[]
  readonly inbound: readonly InboundPeer[]
  readonly conflicts: readonly ClusterConflict[]
  readonly pin: string | null
  readonly observation: 'read' | 'unavailable'
  readonly token?: string
}

interface SecDnsClusterResponse {
  readonly revision: string
  readonly policy: { readonly peers: readonly { readonly name: string; readonly address: string }[] }
  readonly observation?: {
    readonly state: string
    readonly application: string
    readonly peers: readonly AxfrPeer[]
  } | null
}

interface AxfrPeer {
  readonly name: string
  readonly address: string
  readonly transferAllowed?: boolean | null
  readonly notified?: boolean | null
}

/** What the running PowerDNS reports for the saved peers. */
function axfrStatus(locale: 'en' | 'ar', application: string): { readonly tone: StatusTone; readonly label: string } {
  switch (application) {
    case 'applied':
      return { tone: 'ok', label: bi(locale, 'Applied', 'مطبّق') }
    case 'single_node':
      return { tone: 'neutral', label: bi(locale, 'No peers', 'لا يوجد أقران') }
    case 'pending':
      return { tone: 'info', label: bi(locale, 'Saved, not applied yet', 'محفوظ ولم يُطبَّق بعد') }
    case 'drift':
      return { tone: 'warn', label: bi(locale, 'PowerDNS runs other settings', 'يعمل PowerDNS بإعدادات أخرى') }
    default:
      return { tone: 'neutral', label: bi(locale, 'PowerDNS could not be read', 'تعذّرت قراءة PowerDNS') }
  }
}

function axfrAnswer(locale: 'en' | 'ar', value: boolean | null | undefined) {
  if (value === true) return <StatusBadge tone="ok" label={bi(locale, 'On', 'مفعّل')} />
  if (value === false) return <StatusBadge tone="warn" label={bi(locale, 'Off', 'متوقف')} />
  return <StatusBadge tone="neutral" label={bi(locale, 'Unknown', 'غير معروف')} />
}

export default function DnsClusterPage({ surface, section, page }: WorkspacePageProps) {
  const { locale, t, tPage, tSection } = useI18n()
  const { pushToast } = useToast()

  const pageTitle = tPage(surface, page.id, page.name)
  const sectionTitle = tSection(surface, section.id, section.name)
  const breadcrumbs = useMemo(
    () => buildBreadcrumbs(surface, sectionTitle, pageTitle, page.route),
    [surface, sectionTitle, pageTitle, page.route],
  )

  const clusterResource = useLiveResource(async (signal) => {
    const [cluster, secCluster] = await Promise.all([
      apiGet<DnsClusterResponse>('/api/server/dns-cluster', { signal }),
      apiGet<SecDnsClusterResponse>('/api/server/sec/dns-cluster', { signal }),
    ])
    return { cluster, secCluster }
  })
  const { loading, reload: loadCluster } = clusterResource
  const error = clusterResource.error ? extractErrorMessage(clusterResource.error, locale) : null
  const cluster = clusterResource.data?.cluster ?? null
  const secCluster = clusterResource.data?.secCluster ?? null

  const savedSettings = useMemo(
    () =>
      cluster
        ? { enabled: cluster.enabled, threshold: String(cluster.failureThreshold ?? 10), revision: cluster.revision }
        : null,
    [cluster],
  )
  const settingsForm = useLiveForm(savedSettings, { enabled: false, threshold: '10', revision: '' })
  const { enabled, threshold } = settingsForm.values
  const setEnabled = (value: boolean) => settingsForm.set('enabled', value)
  const setThreshold = (value: string) => settingsForm.set('threshold', value)
  const [savingSettings, setSavingSettings] = useState(false)

  // Add member dialog
  const [addMemberOpen, setAddMemberOpenState] = useState(false)
  // Each dialog sends the cluster revision it opened on: a concurrent change is refused, not overwritten.
  const [memberRevision, setMemberRevision] = useState('')
  const setAddMemberOpen = (open: boolean) => {
    if (open) setMemberRevision(cluster?.revision ?? '')
    setAddMemberOpenState(open)
  }
  const [mName, setMName] = useState('')
  const [mAddress, setMAddress] = useState('')
  const [mPort, setMPort] = useState('2087')
  const [mRole, setMRole] = useState<'synchronize' | 'write-only' | 'standalone'>('synchronize')
  const [mPin, setMPin] = useState('')
  const [mToken, setMToken] = useState('')
  const [addingMember, setAddingMember] = useState(false)
  const [memberError, setMemberError] = useState<string | null>(null)

  // Issue inbound token dialog
  const [inboundOpen, setInboundOpenState] = useState(false)
  const [inboundRevision, setInboundRevision] = useState('')
  const setInboundOpen = (open: boolean) => {
    if (open) setInboundRevision(cluster?.revision ?? '')
    setInboundOpenState(open)
  }
  const [inName, setInName] = useState('')
  const [inAddress, setInAddress] = useState('')
  const [issuedToken, setIssuedToken] = useState<string | null>(null)
  const [issuingInbound, setIssuingInbound] = useState(false)

  // Delete confirmations
  const [removeMember, setRemoveMember] = useState<ClusterMember | null>(null)
  const [revokeInbound, setRevokeInbound] = useState<InboundPeer | null>(null)

  // Sync form
  const [syncMode, setSyncMode] = useState<'all-all' | 'one-all' | 'all-here' | 'one-here'>('all-all')
  const [syncZone, setSyncZone] = useState('')
  const [syncMissing, setSyncMissing] = useState(false)
  const [syncing, setSyncing] = useState(false)
  const [syncResult, setSyncResult] = useState<unknown>(null)

  // PowerDNS AXFR peer form
  const [peerName, setPeerName] = useState('')
  const [peerAddress, setPeerAddress] = useState('')
  const [savingPeers, setSavingPeers] = useState(false)

  const handleSaveClusterSettings = async () => {
    if (!cluster || savingSettings) return
    setSavingSettings(true)
    try {
      await apiPut<DnsClusterResponse>('/api/server/dns-cluster', {
        enabled,
        failureThreshold: Math.max(1, Number.parseInt(threshold, 10) || 10),
        expectedRevision: settingsForm.values.revision,
      })
      settingsForm.markSaved()
      pushToast({ title: bi(locale, 'Cluster settings saved', 'تم حفظ إعدادات الكتلة'), tone: 'ok' })
      await loadCluster()
    } catch (err) {
      pushToast({ title: bi(locale, 'Save failed', 'فشل الحفظ'), description: extractErrorMessage(err, locale).message, tone: 'bad' })
    } finally {
      setSavingSettings(false)
    }
  }

  const handleAddMember = async () => {
    if (!cluster || addingMember) return
    setAddingMember(true)
    setMemberError(null)
    try {
      await apiPost<DnsClusterResponse>('/api/server/dns-cluster/members', {
        name: mName.trim().toLowerCase(),
        address: mAddress.trim(),
        port: Number.parseInt(mPort, 10) || 2087,
        pin: mPin.trim(),
        token: mToken.trim(),
        role: mRole,
        expectedRevision: memberRevision,
      })
      setAddMemberOpen(false)
      setMName('')
      setMAddress('')
      setMPin('')
      setMToken('')
      pushToast({ title: bi(locale, 'Cluster member added', 'تمت إضافة عضو الكتلة'), tone: 'ok' })
      await loadCluster()
    } catch (err) {
      setMemberError(extractErrorMessage(err, locale).message)
    } finally {
      setAddingMember(false)
    }
  }

  const handleResetMember = async (name: string) => {
    try {
      await apiPost<DnsClusterResponse>(`/api/server/dns-cluster/members/${encodeURIComponent(name)}/reset`, {})
      pushToast({ title: bi(locale, 'Member re-enabled', 'تمت إعادة تفعيل العضو'), description: name, tone: 'ok' })
      await loadCluster()
    } catch (err) {
      pushToast({ title: bi(locale, 'Reset failed', 'فشلت إعادة التفعيل'), description: extractErrorMessage(err, locale).message, tone: 'bad' })
    }
  }

  const handleIssueInbound = async () => {
    if (!cluster || issuingInbound) return
    setIssuingInbound(true)
    try {
      const next = await apiPost<DnsClusterResponse>('/api/server/dns-cluster/inbound', {
        name: inName.trim().toLowerCase(),
        address: inAddress.trim(),
        expectedRevision: inboundRevision,
      })
      setIssuedToken(next.token ?? null)
      setInName('')
      setInAddress('')
      pushToast({ title: bi(locale, 'Inbound token issued', 'تم إصدار رمز الوارد'), tone: 'ok' })
      await loadCluster()
    } catch (err) {
      pushToast({ title: bi(locale, 'Failed to issue token', 'فشل إصدار الرمز'), description: extractErrorMessage(err, locale).message, tone: 'bad' })
    } finally {
      setIssuingInbound(false)
    }
  }

  const handleRunSync = async () => {
    if (syncing) return
    setSyncing(true)
    try {
      const res = await apiPost('/api/server/dns-cluster/sync', {
        mode: syncMode,
        zone: syncMode.startsWith('one-') ? syncZone.trim().toLowerCase() : null,
        member: null,
        includeMissing: syncMissing,
        force: false,
      })
      setSyncResult(res)
      pushToast({ title: bi(locale, 'DNS sync completed', 'اكتملت مزامنة DNS'), tone: 'ok' })
    } catch (err) {
      pushToast({ title: bi(locale, 'Sync failed', 'فشلت المزامنة'), description: extractErrorMessage(err, locale).message, tone: 'bad' })
    } finally {
      setSyncing(false)
    }
  }

  const saveAxfrPeers = async (peers: readonly { readonly name: string; readonly address: string }[]) => {
    if (!secCluster || savingPeers) return false
    setSavingPeers(true)
    try {
      await apiPut<SecDnsClusterResponse>('/api/server/sec/dns-cluster', {
        expectedRevision: secCluster.revision,
        policy: { peers },
      })
      pushToast({
        title: bi(locale, 'PowerDNS peers saved', 'تم حفظ أقران PowerDNS'),
        description: bi(locale, 'Apply them to change the running server.', 'طبّقها ليتغيّر الخادم العامل.'),
        tone: 'ok',
      })
      await loadCluster()
      return true
    } catch (err) {
      pushToast({ title: bi(locale, 'Failed to save the peers', 'فشل حفظ الأقران'), description: extractErrorMessage(err, locale).message, tone: 'bad' })
      return false
    } finally {
      setSavingPeers(false)
    }
  }

  const handleAddAxfrPeer = async () => {
    if (!secCluster || !peerName.trim() || !peerAddress.trim()) return
    const added = { name: peerName.trim().toLowerCase(), address: peerAddress.trim() }
    if (await saveAxfrPeers([...secCluster.policy.peers, added])) {
      setPeerName('')
      setPeerAddress('')
    }
  }

  const handleApplyAxfr = async () => {
    if (!secCluster || savingPeers) return
    setSavingPeers(true)
    try {
      await apiPost('/api/server/sec/dns-cluster/apply', { expectedRevision: secCluster.revision })
      pushToast({ title: bi(locale, 'PowerDNS cluster config applied', 'تم تطبيق إعدادات كتلة PowerDNS'), tone: 'ok' })
      await loadCluster()
    } catch (err) {
      pushToast({ title: bi(locale, 'Apply failed', 'فشل التطبيق'), description: extractErrorMessage(err, locale).message, tone: 'bad' })
    } finally {
      setSavingPeers(false)
    }
  }

  const memberColumns = useMemo<DataTableColumn<ClusterMember>[]>(() => [
    {
      id: 'name',
      header: bi(locale, 'Member host', 'اسم المضيف'),
      cell: r => <Bdi className="font-mono font-medium text-text">{r.name}</Bdi>,
      sortValue: r => r.name,
      mobileRole: 'primary',
    },
    {
      id: 'address',
      header: bi(locale, 'Address', 'العنوان'),
      cell: r => <Bdi className="font-mono text-[13px]">{`${r.address}:${r.port}`}</Bdi>,
      mobileRole: 'secondary',
    },
    {
      id: 'role',
      header: bi(locale, 'Role', 'الدور'),
      cell: r => <StatusBadge tone="info" label={r.role} />,
      sortValue: r => r.role,
    },
    {
      id: 'runtime',
      header: t('common.status'),
      cell: r => (
        <div className="flex flex-wrap items-center gap-2">
          <StatusBadge
            tone={r.runtime?.state === 'ok' ? 'ok' : r.runtime?.state ? 'warn' : 'neutral'}
            label={r.runtime?.state ?? bi(locale, 'Saved', 'محفوظ')}
          />
          {r.runtime?.pending && (
            <StatusBadge tone="info" label={bi(locale, 'Changes pending', 'تغييرات بانتظار المزامنة')} />
          )}
        </div>
      ),
      mobileRole: 'metric',
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: r => (
        <div className="inline-flex items-center justify-end gap-2">
          <Button variant="secondary" size="sm" leadingIcon={<RotateCw className="size-3.5" />} onClick={() => void handleResetMember(r.name)}>
            {bi(locale, 'Reset', 'إعادة ضبط')}
          </Button>
          <Button variant="ghost" size="sm" iconOnly aria-label={t('common.delete')} onClick={() => setRemoveMember(r)}>
            <Trash2 className="size-4 text-bad" aria-hidden="true" />
          </Button>
        </div>
      ),
    },
  ], [locale, t])

  const membersTab = loading ? (
    <TableSkeleton rows={4} columns={5} />
  ) : error ? (
    <ErrorState message={error.message} unknownOutcome={error.unknownOutcome} onRetry={() => void loadCluster()} />
  ) : (
    <div className="space-y-6">
      <DataTable
        rows={cluster?.members ?? []}
        columns={memberColumns}
        getRowId={r => r.name}
        getRowLabel={r => r.name}
        searchable
        emptyTitle={bi(locale, 'No cluster members configured', 'لا يوجد أعضاء في الكتلة')}
        emptyDescription={bi(locale, 'Add a cluster member using its TLS pin and inbound token.', 'أضف عضو كتلة باستخدام بصمة TLS ورمز الوصول.')}
        emptyAction={
          <Button variant="primary" size="sm" leadingIcon={<Plus className="size-4" />} onClick={() => setAddMemberOpen(true)}>
            {bi(locale, 'Add cluster member', 'إضافة عضو كتلة')}
          </Button>
        }
      />

      {cluster && (
        <Card>
          <CardHeader
            title={bi(locale, 'Cluster synchronization settings', 'إعدادات مزامنة الكتلة')}
          />
          <CardBody>
            <div className="ds-form">
              <Field
                label={bi(locale, 'This server TLS pin (SPKI SHA-256)', 'بصمة TLS لهذا الخادم (SPKI SHA-256)')}
                hint={bi(locale, 'Give this pin to the other members when they add this server.', 'أعطِ هذه البصمة للأعضاء الآخرين عند إضافتهم لهذا الخادم.')}
              >
                {({ id, describedBy }) => cluster.pin ? (
                  <div className="flex flex-wrap items-center gap-2">
                    <Input id={id} aria-describedby={describedBy} readOnly technicalLtr value={cluster.pin} className="flex-1 min-w-0 font-mono" />
                    <Button
                      variant="secondary"
                      size="sm"
                      leadingIcon={<Copy className="size-3.5" aria-hidden="true" />}
                      onClick={() => {
                        const pin = cluster.pin
                        if (!pin) return
                        navigator.clipboard.writeText(pin).then(
                          () => pushToast({ tone: 'ok', title: bi(locale, 'Pin copied', 'تم نسخ البصمة') }),
                          () => pushToast({ tone: 'bad', title: bi(locale, 'The pin could not be copied', 'تعذّر نسخ البصمة') }),
                        )
                      }}
                    >
                      {bi(locale, 'Copy', 'نسخ')}
                    </Button>
                  </div>
                ) : (
                  <p id={id} className="text-[13px] text-muted">{bi(locale, 'The pin of this server could not be read.', 'تعذّرت قراءة بصمة هذا الخادم.')}</p>
                )}
              </Field>
              <LiveFormNotice form={settingsForm} />
              <Switch
                checked={enabled}
                onCheckedChange={setEnabled}
                label={bi(locale, 'Enable DNS cluster synchronization', 'تفعيل مزامنة كتلة DNS')}
              />
              <Field label={bi(locale, 'Failure threshold before disabling a member', 'حد الإخفاقات قبل تعطيل العضو')}>
                {({ id, describedBy, invalid }) => (
                  <Input id={id} aria-describedby={describedBy} aria-invalid={invalid || undefined} type="number" min={1} max={1000} technicalLtr value={threshold} onChange={e => setThreshold(e.target.value)} />
                )}
              </Field>
            </div>
          </CardBody>
          <CardFooter>
            <Button variant="primary" loading={savingSettings} onClick={() => void handleSaveClusterSettings()}>
              {t('common.save')}
            </Button>
          </CardFooter>
        </Card>
      )}
    </div>
  )

  const inboundTab = (
    <div className="space-y-6">
      <DataTable
        rows={cluster?.inbound ?? []}
        getRowId={r => r.name}
        getRowLabel={r => r.name}
        searchable={false}
        toolbarExtra={
          <Button variant="primary" size="sm" leadingIcon={<KeyRound className="size-4" />} onClick={() => { setIssuedToken(null); setInboundOpen(true) }}>
            {bi(locale, 'Issue inbound token', 'إصدار رمز وارد')}
          </Button>
        }
        columns={[
          { id: 'name', header: bi(locale, 'Member host', 'المضيف'), cell: r => <Bdi className="font-mono">{r.name}</Bdi>, mobileRole: 'primary' },
          { id: 'address', header: bi(locale, 'Address', 'العنوان'), cell: r => <Bdi className="font-mono">{r.address}</Bdi>, mobileRole: 'secondary' },
          { id: 'hint', header: bi(locale, 'Token hint', 'تلميح الرمز'), cell: r => <Bdi className="font-mono">…{r.hint}</Bdi>, mobileRole: 'metric' },
          {
            id: 'actions',
            header: t('common.actions'),
            align: 'end',
            mobileRole: 'actions',
            cell: r => (
              <Button variant="danger" size="sm" onClick={() => setRevokeInbound(r)}>
                {bi(locale, 'Revoke', 'إلغاء')}
              </Button>
            ),
          },
        ]}
      />
    </div>
  )

  const syncTab = (
    <div className="space-y-6">
      <Card>
        <CardHeader
          title={bi(locale, 'Manual DNS synchronization', 'مزامنة DNS اليدوية')}
          subtitle={bi(locale, 'Push or pull zone copies across connected cluster members.', 'دفع أو سحب نسخ المناطق عبر أعضاء الكتلة المتصلين.')}
        />
        <CardBody>
          <div className="ds-form">
            <div className="grid grid-cols-1 md:grid-cols-2 gap-4">
              <Field label={bi(locale, 'Sync mode', 'وضع المزامنة')}>
                {({ id, describedBy, invalid }) => (
                  <Select
                    id={id}
                    ariaDescribedBy={describedBy}
                    invalid={invalid}
                    value={syncMode}
                    onValueChange={v => setSyncMode(v as typeof syncMode)}
                    options={[
                      { value: 'all-all', label: bi(locale, 'All zones to all members', 'كل المناطق إلى كل الأعضاء') },
                      { value: 'one-all', label: bi(locale, 'One zone to all members', 'منطقة واحدة إلى كل الأعضاء') },
                      { value: 'all-here', label: bi(locale, 'All zones to this server', 'كل المناطق إلى هذا الخادم') },
                      { value: 'one-here', label: bi(locale, 'One zone to this server', 'منطقة واحدة إلى هذا الخادم') },
                    ]}
                  />
                )}
              </Field>
              {syncMode.startsWith('one-') && (
                <Field label={bi(locale, 'Zone name', 'اسم المنطقة')}>
                  {({ id, describedBy, invalid }) => (
                    <Input id={id} aria-describedby={describedBy} aria-invalid={invalid || undefined} technicalLtr value={syncZone} onChange={e => setSyncZone(e.target.value)} placeholder="example.com" />
                  )}
                </Field>
              )}
            </div>
            <Switch
              checked={syncMissing}
              onCheckedChange={setSyncMissing}
              label={bi(locale, 'Include zones not yet configured on this server', 'تضمين المناطق غير المهيأة على هذا الخادم بعد')}
            />
            {syncResult !== null && (
              <pre className="rounded-control bg-code text-code-text p-3 text-[12px] overflow-x-auto font-mono">
                <Bdi>{JSON.stringify(syncResult, null, 2)}</Bdi>
              </pre>
            )}
          </div>
        </CardBody>
        <CardFooter>
          <Button variant="primary" loading={syncing} onClick={() => void handleRunSync()}>
            {bi(locale, 'Synchronize now', 'مزامنة الآن')}
          </Button>
        </CardFooter>
      </Card>

      <Card>
        <CardHeader
          title={bi(locale, 'PowerDNS AXFR / NOTIFY peers', 'أقران PowerDNS AXFR / NOTIFY')}
          subtitle={bi(locale, 'Secondary nameservers allowed to transfer zones directly via AXFR.', 'خوادم الأسماء الثانوية المسموح لها بنقل المناطق عبر AXFR.')}
          actions={
            <div className="flex flex-wrap items-center gap-2">
              {secCluster && <StatusBadge {...axfrStatus(locale, secCluster.observation?.application ?? 'unavailable')} />}
              <Button variant="primary" size="sm" loading={savingPeers} onClick={() => void handleApplyAxfr()}>
                {bi(locale, 'Apply to PowerDNS', 'تطبيق على PowerDNS')}
              </Button>
            </div>
          }
        />
        <CardBody>
          <div className="space-y-4">
            <DataTable
              rows={(secCluster?.policy.peers ?? []).map(
                (peer): AxfrPeer => secCluster?.observation?.peers.find(seen => seen.name === peer.name && seen.address === peer.address) ?? peer,
              )}
              getRowId={r => r.name}
              getRowLabel={r => r.name}
              searchable={false}
              columns={[
                { id: 'name', header: bi(locale, 'Peer name', 'اسم النظير'), cell: r => <Bdi className="font-mono">{r.name}</Bdi>, mobileRole: 'primary' },
                { id: 'address', header: bi(locale, 'IP address', 'عنوان IP'), cell: r => <Bdi className="font-mono">{r.address}</Bdi>, mobileRole: 'secondary' },
                { id: 'transfer', header: bi(locale, 'Zone transfer', 'نقل المناطق'), cell: r => axfrAnswer(locale, r.transferAllowed) },
                { id: 'notify', header: bi(locale, 'Change notices', 'إشعارات التغيير'), cell: r => axfrAnswer(locale, r.notified) },
                {
                  id: 'actions',
                  header: t('common.actions'),
                  align: 'end',
                  mobileRole: 'actions',
                  cell: r => (
                    <div className="flex flex-wrap items-center justify-end gap-2">
                      <CompareZones peer={r.name} />
                      <Button
                        variant="ghost"
                        size="sm"
                        iconOnly
                        disabled={savingPeers}
                        aria-label={t('common.delete')}
                        onClick={() => void saveAxfrPeers((secCluster?.policy.peers ?? []).filter(peer => peer.name !== r.name))}
                      >
                        <Trash2 className="size-4 text-bad" aria-hidden="true" />
                      </Button>
                    </div>
                  ),
                },
              ]}
            />
            <div className="grid grid-cols-1 sm:grid-cols-3 gap-4 items-end">
              <Field label={bi(locale, 'Peer FQDN', 'اسم المضيف')}>
                {({ id }) => <Input id={id} technicalLtr value={peerName} onChange={e => setPeerName(e.target.value)} placeholder="ns2.example.com" />}
              </Field>
              <Field label={bi(locale, 'Peer IP', 'عنوان IP')}>
                {({ id }) => <Input id={id} technicalLtr value={peerAddress} onChange={e => setPeerAddress(e.target.value)} placeholder="203.0.113.20" />}
              </Field>
              <Button variant="secondary" loading={savingPeers} onClick={() => void handleAddAxfrPeer()}>
                {bi(locale, 'Add AXFR peer', 'إضافة نظير AXFR')}
              </Button>
            </div>
          </div>
        </CardBody>
      </Card>
    </div>
  )

  const tabItems: TabItem[] = [
    { value: 'members', label: bi(locale, 'Cluster members', 'أعضاء الكتلة'), content: membersTab },
    { value: 'inbound', label: bi(locale, 'Inbound tokens', 'رموز الوارد'), content: inboundTab },
    { value: 'sync', label: bi(locale, 'Sync & PowerDNS AXFR', 'المزامنة و AXFR'), content: syncTab },
  ]

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={
          <LiveReadState
            state={cluster?.observation === 'read' ? 'verified' : (page.disposition ?? 'unavailable')}
            detail={cluster?.updatedAt ? formatTimestamp(cluster.updatedAt, locale) : undefined}
          />
        }
        primaryAction={{
          label: bi(locale, 'Add cluster member', 'إضافة عضو كتلة'),
          icon: <Plus className="size-4" />,
          onClick: () => setAddMemberOpen(true),
        }}
        secondaryActions={[
          {
            id: 'refresh',
            label: t('common.refresh'),
            icon: <RefreshCw className="size-4" />,
            onSelect: () => {
              void loadCluster()
            },
          },
        ]}
      />

      <Tabs items={tabItems} />

      <Dialog
        open={addMemberOpen}
        onOpenChange={setAddMemberOpen}
        title={bi(locale, 'Add DNS cluster member', 'إضافة عضو كتلة DNS')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setAddMemberOpen(false)} disabled={addingMember}>{t('common.cancel')}</Button>
            <Button variant="primary" loading={addingMember} onClick={() => void handleAddMember()}>{t('common.add')}</Button>
          </>
        }
      >
        <div className="ds-form">
          <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
            <Field label={bi(locale, 'Member hostname', 'اسم مضيف العضو')} required>
              {({ id }) => <Input id={id} technicalLtr value={mName} onChange={e => setMName(e.target.value)} placeholder="ns2.example.com" />}
            </Field>
            <Field label={bi(locale, 'Address', 'العنوان')} required>
              {({ id }) => <Input id={id} technicalLtr value={mAddress} onChange={e => setMAddress(e.target.value)} placeholder="203.0.113.20" />}
            </Field>
          </div>
          <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
            <Field label={bi(locale, 'Port', 'المنفذ')} required>
              {({ id }) => <Input id={id} type="number" min={1} max={65535} technicalLtr value={mPort} onChange={e => setMPort(e.target.value)} />}
            </Field>
            <Field label={bi(locale, 'Role', 'الدور')} required>
              {({ id }) => (
                <Select
                  id={id}
                  value={mRole}
                  onValueChange={v => setMRole(v as typeof mRole)}
                  options={[
                    { value: 'synchronize', label: bi(locale, 'Synchronize', 'مزامنة') },
                    { value: 'write-only', label: bi(locale, 'Write-only', 'كتابة فقط') },
                    { value: 'standalone', label: bi(locale, 'Standalone', 'مستقل') },
                  ]}
                />
              )}
            </Field>
          </div>
          <Field label={bi(locale, 'Member TLS pin', 'بصمة TLS للعضو')} required>
            {({ id }) => <Input id={id} technicalLtr value={mPin} onChange={e => setMPin(e.target.value)} />}
          </Field>
          <Field label={bi(locale, 'Inbound token from member', 'رمز الوارد من العضو')} required>
            {({ id }) => <Input id={id} type="password" allowPasswordToggle technicalLtr value={mToken} onChange={e => setMToken(e.target.value)} />}
          </Field>
          {memberError && <ErrorState message={memberError} />}
        </div>
      </Dialog>

      <Dialog
        open={inboundOpen}
        onOpenChange={setInboundOpen}
        title={bi(locale, 'Issue inbound cluster token', 'إصدار رمز وارد للكتلة')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setInboundOpen(false)}>{t('common.close')}</Button>
            {!issuedToken && (
              <Button variant="primary" loading={issuingInbound} onClick={() => void handleIssueInbound()}>
                {bi(locale, 'Issue token', 'إصدار الرمز')}
              </Button>
            )}
          </>
        }
      >
        <div className="ds-form">
          {issuedToken ? (
            <div className="rounded-control border border-ok-line bg-ok-soft p-4 space-y-2">
              <p className="text-[13px] font-semibold text-text">
                {bi(locale, 'Copy this token now. It is never displayed again.', 'انسخ هذا الرمز الآن، فلن يُعرض مرة أخرى.')}
              </p>
              <p className="font-mono text-[13px] break-all text-text"><Bdi>{issuedToken}</Bdi></p>
            </div>
          ) : (
            <>
              <Field label={bi(locale, 'Remote hostname', 'اسم المضيف البعيد')} required>
                {({ id }) => <Input id={id} technicalLtr value={inName} onChange={e => setInName(e.target.value)} placeholder="ns1.example.com" />}
              </Field>
              <Field label={bi(locale, 'Remote IP address', 'عنوان IP البعيد')} required>
                {({ id }) => <Input id={id} technicalLtr value={inAddress} onChange={e => setInAddress(e.target.value)} placeholder="203.0.113.10" />}
              </Field>
            </>
          )}
        </div>
      </Dialog>

      <ConfirmDialog
        reversible={false}
        open={Boolean(removeMember)}
        onOpenChange={(open) => { if (!open) setRemoveMember(null) }}
        title={bi(locale, 'Remove cluster member', 'إزالة عضو الكتلة')}
        description={bi(locale, 'This server no longer sends DNS changes to this member. This cannot be undone, but you can add the member again.', 'لن يرسل هذا الخادم تغييرات DNS إلى هذا العضو. لا يمكن التراجع، لكن يمكنك إضافة العضو من جديد.')}
        targetLabel={removeMember?.name ?? ''}
        destructive
        onConfirm={async () => {
          if (!removeMember || !cluster) return
          await apiDelete<DnsClusterResponse>(`/api/server/dns-cluster/members/${encodeURIComponent(removeMember.name)}`, {
            expectedRevision: cluster.revision,
          })
          pushToast({ title: bi(locale, 'Member removed', 'تمت إزالة العضو'), tone: 'ok' })
          await loadCluster()
        }}
      />

      <ConfirmDialog
        reversible={false}
        open={Boolean(revokeInbound)}
        onOpenChange={(open) => { if (!open) setRevokeInbound(null) }}
        title={bi(locale, 'Revoke inbound token', 'إلغاء رمز الوارد')}
        description={bi(locale, 'This server stops accepting DNS changes from this peer. The token cannot be brought back, but you can issue a new one.', 'يتوقف هذا الخادم عن قبول تغييرات DNS من هذا النظير. لا يمكن إعادة الرمز، لكن يمكنك إصدار رمز جديد.')}
        targetLabel={revokeInbound?.name ?? ''}
        destructive
        onConfirm={async () => {
          if (!revokeInbound || !cluster) return
          await apiDelete<DnsClusterResponse>(`/api/server/dns-cluster/inbound/${encodeURIComponent(revokeInbound.name)}`, {
            expectedRevision: cluster.revision,
          })
          pushToast({ title: bi(locale, 'Inbound token revoked', 'تم إلغاء رمز الوارد'), tone: 'ok' })
          await loadCluster()
        }}
      />
    </div>
  )
}
