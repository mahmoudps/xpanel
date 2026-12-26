import { Copy, KeyRound, Plus, RefreshCw, RotateCw, Trash2 } from 'lucide-react'
import { useMemo, useState } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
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
import { StatusBadge, type StatusTone } from '../../../components/StatusBadge.tsx'
import { Switch } from '../../../components/Switch.tsx'
import { Tabs, type TabItem } from '../../../components/Tabs.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { apiDelete, apiGet, apiPost, apiPut } from '../../../lib/api-client.ts'
import { formatNumber, isolate } from '../../../lib/formatters.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import { nameList, partialResult } from '../../../lib/partial-result.ts'
import { stateLabel } from '../../../lib/state-labels.ts'
import type { LocaleCode } from '../../../lib/types.ts'
import {
  buildBreadcrumbs,
  extractErrorMessage,
  formatTimestamp,
  type WorkspacePageProps,
} from './shared.tsx'
import { CompareZones } from './CompareZones.tsx'
import './messages.ts'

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

interface DnsSyncMember {
  readonly member: string
  readonly written: number
  readonly removed: number
  readonly unchanged: number
  readonly conflicts: readonly { readonly zone: string; readonly reason: string }[]
  /** Signed zones: the member has no keys for them. */
  readonly withheld: readonly string[]
  readonly failure: string | null
  readonly skipped: 'standalone' | 'write_only' | 'auto_disabled' | null
}

interface DnsSyncReply {
  readonly members: readonly DnsSyncMember[]
}

/** How a synchronization ended for one member: amber when it did not get, or give, everything it should. */
export function syncOutcome(
  { written, removed, unchanged, conflicts, withheld, failure, skipped }: DnsSyncMember,
  locale: LocaleCode,
): { readonly tone: 'ok' | 'warn' | 'neutral'; readonly label: string; readonly details: readonly string[] } {
  if (skipped) {
    // The role of a member asks for this; only a member the failures switched off needs the operator.
    const tone = skipped === 'auto_disabled' ? 'warn' : 'neutral'
    return { tone, label: translate(locale, 'xwhmMail.dnsCluster.memberSkipped'), details: [stateLabel(locale, skipped)] }
  }
  const zones = [
    ...conflicts.map(({ zone, reason }) => `${isolate(zone, locale)}: ${stateLabel(locale, reason)}`),
    ...(withheld.length > 0 ? [translate(locale, 'xwhmMail.dnsCluster.signedZonesNotSent', { zones: nameList(withheld, locale) })] : []),
  ]
  if (failure) {
    return { tone: 'warn', label: translate(locale, 'xwhmMail.dnsCluster.memberFailed'), details: [stateLabel(locale, failure), ...zones] }
  }
  const counts = translate(locale, 'xwhmMail.dnsCluster.zonesWrittenRemovedUnchanged', {
    written: formatNumber(written, locale), removed: formatNumber(removed, locale), unchanged: formatNumber(unchanged, locale),
  })
  return zones.length > 0
    ? { tone: 'warn', label: translate(locale, 'xwhmMail.dnsCluster.memberIncomplete'), details: [counts, ...zones] }
    : { tone: 'ok', label: translate(locale, 'xwhmMail.dnsCluster.memberSynced'), details: [counts] }
}

export function SyncOutcomes({ reply, locale }: { readonly reply: DnsSyncReply; readonly locale: LocaleCode }) {
  const rows = reply.members.map(member => ({ member: member.member, ...syncOutcome(member, locale) }))
  return (
    <DataTable
      rows={rows}
      columns={[
        {
          id: 'member',
          header: translate(locale, 'xwhmMail.dnsCluster.memberHostHeader'),
          cell: row => <Bdi className="font-mono text-[13px]">{row.member}</Bdi>,
          mobileRole: 'primary',
        },
        {
          id: 'result',
          header: translate(locale, 'xwhmMail.dnsCluster.syncResult'),
          cell: row => <StatusBadge tone={row.tone} label={row.label} />,
          mobileRole: 'metric',
        },
        {
          id: 'details',
          header: translate(locale, 'xwhmMail.dnsCluster.syncDetails'),
          cell: row => row.details.map(detail => <p key={detail}>{detail}</p>),
          mobileRole: 'secondary',
        },
      ]}
      getRowId={row => row.member}
      searchable={false}
      emptyTitle={translate(locale, 'xwhmMail.dnsCluster.noClusterMembersConfigured')}
    />
  )
}

/** What the running PowerDNS reports for the saved peers. */
function axfrStatus(locale: 'en' | 'ar', application: string): { readonly tone: StatusTone; readonly label: string } {
  switch (application) {
    case 'applied':
      return { tone: 'ok', label: translate(locale, 'xwhmMail.dnsCluster.applied') }
    case 'single_node':
      return { tone: 'neutral', label: translate(locale, 'xwhmMail.dnsCluster.noPeers') }
    case 'pending':
      return { tone: 'info', label: translate(locale, 'xwhmMail.dnsCluster.savedNotAppliedYet') }
    case 'drift':
      return { tone: 'warn', label: translate(locale, 'xwhmMail.dnsCluster.powerdnsRunsOtherSettings') }
    default:
      return { tone: 'neutral', label: translate(locale, 'xwhmMail.dnsCluster.powerdnsCouldNotRead') }
  }
}

function axfrAnswer(locale: 'en' | 'ar', value: boolean | null | undefined) {
  if (value === true) return <StatusBadge tone="ok" label={translate(locale, 'xwhmMail.dnsCluster.on')} />
  if (value === false) return <StatusBadge tone="warn" label={translate(locale, 'xwhmMail.dnsCluster.off')} />
  return <StatusBadge tone="neutral" label={translate(locale, 'common.unknown')} />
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
  const [syncResult, setSyncResult] = useState<DnsSyncReply | null>(null)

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
      pushToast({ title: translate(locale, 'xwhmMail.dnsCluster.clusterSettingsSaved'), tone: 'ok' })
      await loadCluster()
    } catch (err) {
      pushToast({ title: translate(locale, 'xwhmMail.common.saveFailed'), description: extractErrorMessage(err, locale).message, tone: 'bad' })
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
      pushToast({ title: translate(locale, 'xwhmMail.dnsCluster.clusterMemberAdded'), tone: 'ok' })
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
      pushToast({ title: translate(locale, 'xwhmMail.dnsCluster.memberReenabled'), description: name, tone: 'ok' })
      await loadCluster()
    } catch (err) {
      pushToast({ title: translate(locale, 'xwhmMail.dnsCluster.resetFailed'), description: extractErrorMessage(err, locale).message, tone: 'bad' })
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
      pushToast({ title: translate(locale, 'xwhmMail.dnsCluster.inboundTokenIssued'), tone: 'ok' })
      await loadCluster()
    } catch (err) {
      pushToast({ title: translate(locale, 'xwhmMail.dnsCluster.failedIssueToken'), description: extractErrorMessage(err, locale).message, tone: 'bad' })
    } finally {
      setIssuingInbound(false)
    }
  }

  const handleRunSync = async () => {
    if (syncing) return
    setSyncing(true)
    try {
      const res = await apiPost<DnsSyncReply>('/api/server/dns-cluster/sync', {
        mode: syncMode,
        zone: syncMode.startsWith('one-') ? syncZone.trim().toLowerCase() : null,
        member: null,
        includeMissing: syncMissing,
        force: false,
      })
      setSyncResult(res)
      pushToast(partialResult(locale, {
        title: translate(locale, 'xwhmMail.dnsCluster.dnsSyncCompleted'),
        failed: res.members.filter(member => syncOutcome(member, locale).tone === 'warn').map(({ member }) => member),
      }))
    } catch (err) {
      pushToast({ title: translate(locale, 'xwhmMail.dnsCluster.syncFailed'), description: extractErrorMessage(err, locale).message, tone: 'bad' })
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
        title: translate(locale, 'xwhmMail.dnsCluster.powerdnsPeersSaved'),
        description: translate(locale, 'xwhmMail.dnsCluster.applyThemChangeRunningServer'),
        tone: 'ok',
      })
      await loadCluster()
      return true
    } catch (err) {
      pushToast({ title: translate(locale, 'xwhmMail.dnsCluster.failedSavePeers'), description: extractErrorMessage(err, locale).message, tone: 'bad' })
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
      pushToast({ title: translate(locale, 'xwhmMail.dnsCluster.powerdnsClusterConfigApplied'), tone: 'ok' })
      await loadCluster()
    } catch (err) {
      pushToast({ title: translate(locale, 'xwhmMail.common.applyFailed'), description: extractErrorMessage(err, locale).message, tone: 'bad' })
    } finally {
      setSavingPeers(false)
    }
  }

  const roles = [
    { value: 'synchronize', label: translate(locale, 'xwhmMail.dnsCluster.synchronize') },
    { value: 'write-only', label: translate(locale, 'xwhmMail.dnsCluster.writeonly') },
    { value: 'standalone', label: translate(locale, 'xwhmMail.dnsCluster.standalone') },
  ]

  const memberColumns = useMemo<DataTableColumn<ClusterMember>[]>(() => [
    {
      id: 'name',
      header: translate(locale, 'xwhmMail.dnsCluster.memberHost'),
      cell: r => <Bdi className="font-mono font-medium text-text">{r.name}</Bdi>,
      sortValue: r => r.name,
      mobileRole: 'primary',
    },
    {
      id: 'address',
      header: translate(locale, 'xwhmMail.dnsCluster.address'),
      cell: r => <Bdi className="font-mono text-[13px]">{`${r.address}:${r.port}`}</Bdi>,
      mobileRole: 'secondary',
    },
    {
      id: 'role',
      header: translate(locale, 'xwhmMail.dnsCluster.role'),
      cell: r => <StatusBadge tone="info" label={roles.find(role => role.value === r.role)?.label ?? r.role} />,
      sortValue: r => r.role,
    },
    {
      id: 'runtime',
      header: t('common.status'),
      cell: r => (
        <div className="flex flex-wrap items-center gap-2">
          <StatusBadge
            tone={r.runtime?.state === 'ok' ? 'ok' : r.runtime?.state ? 'warn' : 'neutral'}
            label={r.runtime?.state ? stateLabel(locale, r.runtime.state) : translate(locale, 'xwhmMail.dnsCluster.saved')}
          />
          {r.runtime?.pending && (
            <StatusBadge tone="info" label={translate(locale, 'xwhmMail.dnsCluster.changesPending')} />
          )}
        </div>
      ),
      mobileRole: 'metric',
    },
  ], [locale, t])

  const memberActions: readonly RowAction<ClusterMember>[] = [
    {
      id: 'reset',
      action: r => (
        <Button variant="secondary" size="sm" leadingIcon={<RotateCw className="size-3.5" />} onClick={() => void handleResetMember(r.name)}>
          {translate(locale, 'common.reset')}
        </Button>
      ),
    },
    {
      id: 'delete',
      action: r => (
        <Button variant="ghost" size="sm" iconOnly aria-label={t('common.delete')} onClick={() => setRemoveMember(r)}>
          <Trash2 className="size-4 text-bad" aria-hidden="true" />
        </Button>
      ),
    },
  ]

  const membersTab = loading ? (
    <TableSkeleton rows={4} columns={5} />
  ) : error ? (
    <ErrorState message={error.message} unknownOutcome={error.unknownOutcome} onRetry={() => void loadCluster()} />
  ) : (
    <div className="space-y-6">
      <DataTable
        rows={cluster?.members ?? []}
        columns={memberColumns}
        rowActions={memberActions}
        getRowId={r => r.name}
        getRowLabel={r => r.name}
        searchable
        emptyTitle={translate(locale, 'xwhmMail.dnsCluster.noClusterMembersConfigured')}
        emptyDescription={translate(locale, 'xwhmMail.dnsCluster.addClusterMemberUsingTls')}
        emptyAction={
          <Button variant="primary" size="sm" leadingIcon={<Plus className="size-4" />} onClick={() => setAddMemberOpen(true)}>
            {translate(locale, 'xwhmMail.dnsCluster.addClusterMember')}
          </Button>
        }
      />

      {cluster && (
        <Card>
          <CardHeader
            title={translate(locale, 'xwhmMail.dnsCluster.clusterSynchronizationSettings')}
          />
          <CardBody>
            <div className="ds-form">
              <Field
                label={translate(locale, 'xwhmMail.dnsCluster.serverTlsPinSpkiSha256')}
                hint={translate(locale, 'xwhmMail.dnsCluster.givePinOtherMembersWhen')}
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
                          () => pushToast({ tone: 'ok', title: translate(locale, 'xwhmMail.dnsCluster.pinCopied') }),
                          () => pushToast({ tone: 'bad', title: translate(locale, 'xwhmMail.dnsCluster.pinCouldNotCopied') }),
                        )
                      }}
                    >
                      {translate(locale, 'xwhmMail.dnsCluster.copy')}
                    </Button>
                  </div>
                ) : (
                  <p id={id} className="text-[13px] text-muted">{translate(locale, 'xwhmMail.dnsCluster.pinServerCouldNotRead')}</p>
                )}
              </Field>
              <LiveFormNotice form={settingsForm} />
              <div className="flex flex-wrap items-end gap-x-8 gap-y-2">
                <Switch
                  className="max-sm:w-full"
                  checked={enabled}
                  onCheckedChange={setEnabled}
                  label={translate(locale, 'xwhmMail.dnsCluster.enableDnsClusterSynchronization')}
                />
                <Field className="w-full sm:w-72" label={translate(locale, 'xwhmMail.dnsCluster.failureThresholdBeforeDisablingMember')}>
                  {({ id, describedBy, invalid }) => (
                    <Input id={id} aria-describedby={describedBy} aria-invalid={invalid || undefined} type="number" min={1} max={1000} technicalLtr value={threshold} onChange={e => setThreshold(e.target.value)} />
                  )}
                </Field>
              </div>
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
            {translate(locale, 'xwhmMail.dnsCluster.issueInboundToken')}
          </Button>
        }
        columns={[
          { id: 'name', header: translate(locale, 'xwhmMail.dnsCluster.memberHostHeader'), cell: r => <Bdi className="font-mono">{r.name}</Bdi>, mobileRole: 'primary' },
          { id: 'address', header: translate(locale, 'xwhmMail.dnsCluster.address'), cell: r => <Bdi className="font-mono">{r.address}</Bdi>, mobileRole: 'secondary' },
          { id: 'hint', header: translate(locale, 'xwhmMail.dnsCluster.tokenHint'), cell: r => <Bdi className="font-mono">…{r.hint}</Bdi>, mobileRole: 'metric' },
        ]}
        rowActions={[
          {
            id: 'revoke',
            action: r => (
              <Button variant="danger" size="sm" onClick={() => setRevokeInbound(r)}>
                {translate(locale, 'xwhmMail.dnsCluster.revoke')}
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
          title={translate(locale, 'xwhmMail.dnsCluster.manualDnsSynchronization')}
          subtitle={translate(locale, 'xwhmMail.dnsCluster.pushPullZoneCopiesAcross')}
        />
        <CardBody>
          <div className="ds-form">
            <div className="grid grid-cols-1 md:grid-cols-2 gap-4">
              <Field label={translate(locale, 'xwhmMail.dnsCluster.syncMode')}>
                {({ id, describedBy, invalid }) => (
                  <Select
                    id={id}
                    ariaDescribedBy={describedBy}
                    invalid={invalid}
                    value={syncMode}
                    onValueChange={v => setSyncMode(v as typeof syncMode)}
                    options={[
                      { value: 'all-all', label: translate(locale, 'xwhmMail.dnsCluster.allZonesAllMembers') },
                      { value: 'one-all', label: translate(locale, 'xwhmMail.dnsCluster.oneZoneAllMembers') },
                      { value: 'all-here', label: translate(locale, 'xwhmMail.dnsCluster.allZonesServer') },
                      { value: 'one-here', label: translate(locale, 'xwhmMail.dnsCluster.oneZoneServer') },
                    ]}
                  />
                )}
              </Field>
              {syncMode.startsWith('one-') && (
                <Field label={translate(locale, 'xwhmMail.dnsCluster.zoneName')}>
                  {({ id, describedBy, invalid }) => (
                    <Input id={id} aria-describedby={describedBy} aria-invalid={invalid || undefined} technicalLtr value={syncZone} onChange={e => setSyncZone(e.target.value)} placeholder="example.com" />
                  )}
                </Field>
              )}
            </div>
            <Switch
              checked={syncMissing}
              onCheckedChange={setSyncMissing}
              label={translate(locale, 'xwhmMail.dnsCluster.includeZonesNotYetConfigured')}
            />
            {syncResult !== null && <SyncOutcomes reply={syncResult} locale={locale} />}
          </div>
        </CardBody>
        <CardFooter>
          <Button variant="primary" loading={syncing} onClick={() => void handleRunSync()}>
            {translate(locale, 'xwhmMail.dnsCluster.synchronizeNow')}
          </Button>
        </CardFooter>
      </Card>

      <Card>
        <CardHeader
          title={translate(locale, 'xwhmMail.dnsCluster.powerdnsAxfrNotifyPeers')}
          subtitle={translate(locale, 'xwhmMail.dnsCluster.secondaryNameserversAllowedTransferZones')}
          actions={
            <div className="flex flex-wrap items-center gap-2">
              {secCluster && <StatusBadge {...axfrStatus(locale, secCluster.observation?.application ?? 'unavailable')} />}
              <Button variant="primary" size="sm" loading={savingPeers} onClick={() => void handleApplyAxfr()}>
                {translate(locale, 'xwhmMail.dnsCluster.applyPowerdns')}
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
                { id: 'name', header: translate(locale, 'xwhmMail.dnsCluster.peerName'), className: 'sm:min-w-36', cell: r => <Bdi className="font-mono">{r.name}</Bdi>, mobileRole: 'primary' },
                { id: 'address', header: translate(locale, 'xwhmMail.dnsCluster.ipAddress'), className: 'sm:min-w-40', cell: r => <Bdi className="font-mono">{r.address}</Bdi>, mobileRole: 'secondary' },
                { id: 'transfer', header: translate(locale, 'xwhmMail.dnsCluster.zoneTransfer'), cell: r => axfrAnswer(locale, r.transferAllowed) },
                { id: 'notify', header: translate(locale, 'xwhmMail.dnsCluster.changeNotices'), cell: r => axfrAnswer(locale, r.notified) },
              ]}
              rowActions={[
                { id: 'compare', action: r => <CompareZones peer={r.name} /> },
                {
                  id: 'delete',
                  action: r => (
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
                  ),
                },
              ]}
            />
            <div className="grid grid-cols-1 sm:grid-cols-3 gap-4 items-end">
              <Field label={translate(locale, 'xwhmMail.dnsCluster.peerFqdn')}>
                {({ id }) => <Input id={id} technicalLtr value={peerName} onChange={e => setPeerName(e.target.value)} placeholder="ns2.example.com" />}
              </Field>
              <Field label={translate(locale, 'xwhmMail.dnsCluster.peerIp')}>
                {({ id }) => <Input id={id} technicalLtr value={peerAddress} onChange={e => setPeerAddress(e.target.value)} placeholder="203.0.113.20" />}
              </Field>
              <Button variant="secondary" loading={savingPeers} onClick={() => void handleAddAxfrPeer()}>
                {translate(locale, 'xwhmMail.dnsCluster.addAxfrPeer')}
              </Button>
            </div>
          </div>
        </CardBody>
      </Card>
    </div>
  )

  const tabItems: TabItem[] = [
    { value: 'members', label: translate(locale, 'xwhmMail.dnsCluster.clusterMembers'), content: membersTab },
    { value: 'inbound', label: translate(locale, 'xwhmMail.dnsCluster.inboundTokens'), content: inboundTab },
    { value: 'sync', label: translate(locale, 'xwhmMail.dnsCluster.syncPowerdnsAxfr'), content: syncTab },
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
          label: translate(locale, 'xwhmMail.dnsCluster.addClusterMember'),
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
        title={translate(locale, 'xwhmMail.dnsCluster.addDnsClusterMember')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setAddMemberOpen(false)} disabled={addingMember}>{t('common.cancel')}</Button>
            <Button variant="primary" loading={addingMember} onClick={() => void handleAddMember()}>{t('common.add')}</Button>
          </>
        }
      >
        <div className="ds-form">
          <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
            <Field label={translate(locale, 'xwhmMail.dnsCluster.memberHostname')} required>
              {({ id }) => <Input id={id} technicalLtr value={mName} onChange={e => setMName(e.target.value)} placeholder="ns2.example.com" />}
            </Field>
            <Field label={translate(locale, 'xwhmMail.dnsCluster.address')} required>
              {({ id }) => <Input id={id} technicalLtr value={mAddress} onChange={e => setMAddress(e.target.value)} placeholder="203.0.113.20" />}
            </Field>
          </div>
          <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
            <Field label={translate(locale, 'xwhmMail.dnsCluster.port')} required>
              {({ id }) => <Input id={id} type="number" min={1} max={65535} technicalLtr value={mPort} onChange={e => setMPort(e.target.value)} />}
            </Field>
            <Field label={translate(locale, 'xwhmMail.dnsCluster.role')} required>
              {({ id }) => (
                <Select
                  id={id}
                  value={mRole}
                  onValueChange={v => setMRole(v as typeof mRole)}
                  options={roles}
                />
              )}
            </Field>
          </div>
          <Field label={translate(locale, 'xwhmMail.dnsCluster.memberTlsPin')} required>
            {({ id }) => <Input id={id} technicalLtr value={mPin} onChange={e => setMPin(e.target.value)} />}
          </Field>
          <Field label={translate(locale, 'xwhmMail.dnsCluster.inboundTokenMember')} required>
            {({ id }) => <Input id={id} type="password" allowPasswordToggle technicalLtr value={mToken} onChange={e => setMToken(e.target.value)} />}
          </Field>
          {memberError && <ErrorState message={memberError} />}
        </div>
      </Dialog>

      <Dialog
        open={inboundOpen}
        onOpenChange={setInboundOpen}
        title={translate(locale, 'xwhmMail.dnsCluster.issueInboundClusterToken')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setInboundOpen(false)}>{t('common.close')}</Button>
            {!issuedToken && (
              <Button variant="primary" loading={issuingInbound} onClick={() => void handleIssueInbound()}>
                {translate(locale, 'xwhmMail.dnsCluster.issueToken')}
              </Button>
            )}
          </>
        }
      >
        <div className="ds-form">
          {issuedToken ? (
            <div className="rounded-control border border-ok-line bg-ok-soft p-4 space-y-2">
              <p className="text-[13px] font-semibold text-text">
                {translate(locale, 'xwhmMail.dnsCluster.copyTokenNowNeverDisplayed')}
              </p>
              <p className="font-mono text-[13px] break-all text-text"><Bdi>{issuedToken}</Bdi></p>
            </div>
          ) : (
            <>
              <Field label={translate(locale, 'xwhmMail.dnsCluster.remoteHostname')} required>
                {({ id }) => <Input id={id} technicalLtr value={inName} onChange={e => setInName(e.target.value)} placeholder="ns1.example.com" />}
              </Field>
              <Field label={translate(locale, 'xwhmMail.dnsCluster.remoteIpAddress')} required>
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
        title={translate(locale, 'xwhmMail.dnsCluster.removeClusterMember')}
        description={translate(locale, 'xwhmMail.dnsCluster.serverNoLongerSendsDns')}
        targetLabel={removeMember?.name ?? ''}
        destructive
        onConfirm={async () => {
          if (!removeMember || !cluster) return
          await apiDelete<DnsClusterResponse>(`/api/server/dns-cluster/members/${encodeURIComponent(removeMember.name)}`, {
            expectedRevision: cluster.revision,
          })
          pushToast({ title: translate(locale, 'xwhmMail.dnsCluster.memberRemoved'), tone: 'ok' })
          await loadCluster()
        }}
      />

      <ConfirmDialog
        reversible={false}
        open={Boolean(revokeInbound)}
        onOpenChange={(open) => { if (!open) setRevokeInbound(null) }}
        title={translate(locale, 'xwhmMail.dnsCluster.revokeInboundToken')}
        description={translate(locale, 'xwhmMail.dnsCluster.serverStopsAcceptingDnsChanges')}
        targetLabel={revokeInbound?.name ?? ''}
        destructive
        onConfirm={async () => {
          if (!revokeInbound || !cluster) return
          await apiDelete<DnsClusterResponse>(`/api/server/dns-cluster/inbound/${encodeURIComponent(revokeInbound.name)}`, {
            expectedRevision: cluster.revision,
          })
          pushToast({ title: translate(locale, 'xwhmMail.dnsCluster.inboundTokenRevoked'), tone: 'ok' })
          await loadCluster()
        }}
      />
    </div>
  )
}
