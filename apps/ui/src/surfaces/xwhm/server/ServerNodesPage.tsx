import { CheckCircle2, KeyRound, Link2, Plus, RefreshCw, Server, Trash2 } from 'lucide-react'
import { useMemo, useState } from 'react'
import type { LocaleCode } from '../../../lib/types.ts'
import {
  Bdi,
  Button,
  Card,
  CardBody,
  CardHeader,
  ConfirmDialog,
  DataTable,
  Dialog,
  Drawer,
  ErrorState,
  Field,
  Input,
  LiveReadState,
  PageHeader,
  Select,
  Skeleton,
  StatStrip,
  Tabs,
  StatusBadge,
  useToast,
  type DataTableColumn,
} from '../../../components/index.ts'
import { apiDelete, apiGet, apiPatch, apiPost } from '../../../lib/api-client.ts'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { stateLabel } from '../../../lib/state-labels.ts'
import { ConfigCluster } from './ConfigCluster.tsx'
import {
  extractErrorInfo,
  formatCount,
  formatTimestamp,
  usePageIdentity,
  type WorkspacePageProps,
} from './shared.tsx'
import { translate } from '../../../lib/i18n.tsx'
import './messages.ts'

type NodeRole = 'web' | 'dns' | 'mail' | 'db' | 'all'

interface ManagedNodeRow {
  readonly id: string
  readonly label: string
  readonly hostname: string
  readonly port: number
  readonly fingerprint: string
  readonly role: NodeRole
  readonly version: string
  readonly linkedAt: string
}

interface NodesResponse {
  readonly config: {
    readonly nodes: readonly ManagedNodeRow[]
  }
  readonly savedRevision: string
  readonly invalid: boolean
  readonly thisServer: {
    readonly hostname: string | null
    readonly id: string
  }
  readonly singleNode: boolean
  readonly channel: {
    readonly verification: 'available' | 'unavailable'
    readonly reason: string | null
  }
  readonly invitations: {
    readonly active: number
    readonly expiresAt: string | null
  }
}

interface VerifyResponse {
  readonly id: string
  readonly enrollment: 'verified' | 'unreachable'
  readonly reason: string | null
  readonly observedFingerprint: string | null
}

/** Why the peer channel or a node check failed, in words; an unknown reason shows as its code. */
function reasonText(reason: string | null, locale: LocaleCode): string | undefined {
  switch (reason) {
    case null:
      return undefined
    case 'public_origin_required':
      return translate(locale, 'xwhmServer.serverNodes.setPublicXwhmAddressServer')
    case 'management_tls_unavailable':
      return translate(locale, 'xwhmServer.serverNodes.managementCertificateServerCouldNot')
    case 'fingerprint_mismatch':
      return translate(locale, 'xwhmServer.serverNodes.nodePresentsDifferentCertificatePinned')
    case 'node_unreachable':
      return translate(locale, 'xwhmServer.serverNodes.nodeCouldNotReached')
    case 'auth_refused':
      return translate(locale, 'xwhmServer.serverNodes.nodeRefusedCredentialServer')
    case 'identity_mismatch':
      return translate(locale, 'xwhmServer.serverNodes.nodeAnsweredAnotherIdentity')
    case 'node_credential_missing':
      return translate(locale, 'xwhmServer.serverNodes.storedLinkCredentialMissingLink')
    default:
      return reason
  }
}

export default function ServerNodesPage(props: WorkspacePageProps) {
  const { locale, t, pageTitle, breadcrumbs, capabilityState } = usePageIdentity(props)
  const { pushToast } = useToast()

  const { data, loading, error: loadError, reload: loadNodes } = useLiveResource((signal) =>
    apiGet<NodesResponse>('/api/server/nodes', { signal }),
  )
  const error = loadError ? extractErrorInfo(loadError, locale) : null
  const [verificationMap, setVerificationMap] = useState<Record<string, VerifyResponse>>({})

  const [linkDrawerOpen, setLinkDrawerOpen] = useState(false)
  const [joinCode, setJoinCode] = useState('')
  const [joinLabel, setJoinLabel] = useState('')
  const [joinRole, setJoinRole] = useState<NodeRole>('all')
  const [linking, setLinking] = useState(false)

  const [editingNode, setEditingNode] = useState<ManagedNodeRow | null>(null)
  const [editLabel, setEditLabel] = useState('')
  const [editRole, setEditRole] = useState<NodeRole>('all')
  // A new pin, offered when the last check saw another certificate; empty keeps the saved pin.
  const [editFingerprint, setEditFingerprint] = useState('')
  const [savingEdit, setSavingEdit] = useState(false)
  // The revision the edit dialog was opened at: a concurrent change makes the save fail (409).
  const [editRevision, setEditRevision] = useState('')

  const [invitationResult, setInvitationResult] = useState<{ code: string; expiresAt: string } | null>(null)
  const [creatingInvite, setCreatingInvite] = useState(false)
  const [verifyingId, setVerifyingId] = useState<string | null>(null)
  const [unlinkTarget, setUnlinkTarget] = useState<ManagedNodeRow | null>(null)
  // The node the peer could not be told about: unlinking it again forgets it here only.
  const [forceTarget, setForceTarget] = useState<ManagedNodeRow | null>(null)

  const roleOptions = useMemo(
    () => [
      { value: 'all', label: translate(locale, 'xwhmServer.serverNodes.allRolesFullNode') },
      { value: 'web', label: translate(locale, 'xwhmServer.serverNodes.webHostingNode') },
      { value: 'dns', label: translate(locale, 'xwhmServer.serverNodes.dnsClusterNode') },
      { value: 'mail', label: translate(locale, 'xwhmServer.serverNodes.mailRelayMxNode') },
      { value: 'db', label: translate(locale, 'xwhmServer.serverNodes.databaseNode') },
    ],
    [locale],
  )

  const handleCreateInvitation = async () => {
    setCreatingInvite(true)
    try {
      const res = await apiPost<{ code: string; expiresAt: string }>('/api/server/nodes/invitations', {})
      setInvitationResult(res)
      await loadNodes()
    } catch (err) {
      const parsed = extractErrorInfo(err, locale)
      pushToast({
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
        title: translate(locale, 'xwhmServer.serverNodes.couldNotGenerateLinkCode'),
        description: parsed.message,
      })
    } finally {
      setCreatingInvite(false)
    }
  }

  const handleLinkNode = async () => {
    if (!joinCode.trim() || !joinLabel.trim()) {
      pushToast({
        tone: 'bad',
        title: translate(locale, 'xwhmServer.serverNodes.linkCodeNodeLabelRequired'),
      })
      return
    }
    setLinking(true)
    try {
      await apiPost('/api/server/nodes/link', {
        code: joinCode.trim(),
        label: joinLabel.trim(),
        role: joinRole,
      })
      setLinkDrawerOpen(false)
      setJoinCode('')
      setJoinLabel('')
      pushToast({
        tone: 'ok',
        title: translate(locale, 'xwhmServer.serverNodes.serverNodeLinked'),
      })
      await loadNodes()
    } catch (err) {
      const parsed = extractErrorInfo(err, locale)
      pushToast({
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
        title: translate(locale, 'xwhmServer.serverNodes.nodeLinkFailed'),
        description: parsed.message,
      })
    } finally {
      setLinking(false)
    }
  }

  const handleVerifyNode = async (node: ManagedNodeRow) => {
    setVerifyingId(node.id)
    try {
      const res = await apiPost<VerifyResponse>('/api/server/nodes/verify', { id: node.id })
      setVerificationMap((prev) => ({ ...prev, [node.id]: res }))
      pushToast({
        tone: res.enrollment === 'verified' ? 'ok' : 'warn',
        title: res.enrollment === 'verified'
          ? translate(locale, 'xwhmServer.serverNodes.peerChannelVerified')
          : translate(locale, 'xwhmServer.serverNodes.peerNodeUnreachable'),
        description: reasonText(res.reason, locale),
      })
    } catch (err) {
      const parsed = extractErrorInfo(err, locale)
      pushToast({
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
        title: translate(locale, 'xwhmServer.serverNodes.verificationCheckFailed'),
        description: parsed.message,
      })
    } finally {
      setVerifyingId(null)
    }
  }

  const handleSaveEdit = async () => {
    if (!editingNode || !data) return
    setSavingEdit(true)
    try {
      await apiPatch(`/api/server/nodes/${encodeURIComponent(editingNode.id)}`, {
        expectedSavedRevision: editRevision,
        label: editLabel.trim(),
        role: editRole,
        ...(editFingerprint.trim() && editFingerprint.trim().toLowerCase() !== editingNode.fingerprint
          ? { fingerprint: editFingerprint.trim().toLowerCase() }
          : {}),
      })
      setEditingNode(null)
      pushToast({
        tone: 'ok',
        title: translate(locale, 'xwhmServer.serverNodes.nodeUpdated'),
      })
      await loadNodes()
    } catch (err) {
      const parsed = extractErrorInfo(err, locale)
      pushToast({
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
        title: translate(locale, 'xwhmServer.serverNodes.failedUpdateNode'),
        description: parsed.message,
      })
    } finally {
      setSavingEdit(false)
    }
  }

  const unlink = async (node: ManagedNodeRow, force: boolean) => {
    if (!data) return
    try {
      const res = await apiDelete<{ peerNotified: boolean }>(`/api/server/nodes/${encodeURIComponent(node.id)}`, {
        expectedSavedRevision: data.savedRevision,
        ...(force ? { force: true } : {}),
      })
      pushToast({
        tone: res.peerNotified ? 'ok' : 'warn',
        title: translate(locale, 'xwhmServer.serverNodes.nodeUnlinked'),
        description: res.peerNotified
          ? undefined
          : translate(locale, 'xwhmServer.serverNodes.peerNotToldRemoveServer'),
      })
    } catch (err) {
      const parsed = extractErrorInfo(err, locale)
      if (!force && parsed.code === 'PRECONDITION_FAILED') {
        setForceTarget(node)
        return
      }
      pushToast({
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
        title: translate(locale, 'xwhmServer.serverNodes.couldNotUnlinkNode'),
        description: reasonText(parsed.reason, locale) ?? parsed.message,
      })
    }
    await loadNodes()
  }

  const columns = useMemo<DataTableColumn<ManagedNodeRow>[]>(
    () => [
      {
        id: 'label',
        header: translate(locale, 'xwhmServer.serverNodes.node'),
        mobileRole: 'primary',
        sortValue: (row) => row.label,
        cell: (row) => (
          <div>
            <div className="font-medium text-text-1">{row.label}</div>
            <div className="font-mono text-[12px] text-text-2">
              <Bdi>{`${row.hostname}:${row.port}`}</Bdi>
            </div>
          </div>
        ),
      },
      {
        id: 'role',
        header: translate(locale, 'xwhmServer.common.role'),
        mobileRole: 'secondary',
        cell: (row) => <StatusBadge tone="info" label={roleOptions.find((o) => o.value === row.role)?.label ?? row.role} />,
      },
      {
        id: 'fingerprint',
        header: translate(locale, 'xwhmServer.serverNodes.tlsFingerprint'),
        cell: (row) => (
          <span className="font-mono text-[12px] text-text-2">
            <Bdi>{row.fingerprint.slice(0, 16)}…</Bdi>
          </span>
        ),
      },
      {
        id: 'status',
        header: translate(locale, 'xwhmServer.serverNodes.channel'),
        mobileRole: 'metric',
        cell: (row) => {
          const v = verificationMap[row.id]
          if (!v) {
            return <span className="text-[13px] text-text-2"><Bdi>{row.version}</Bdi></span>
          }
          return (
            <StatusBadge
              tone={v.enrollment === 'verified' ? 'ok' : 'warn'}
              label={v.enrollment === 'verified' ? translate(locale, 'xwhmServer.serverNodes.verified') : translate(locale, 'xwhmServer.serverNodes.unreachable')}
            />
          )
        },
      },
      {
        id: 'actions',
        header: t('common.actions'),
        align: 'end',
        mobileRole: 'actions',
        cell: (row) => (
          <div className="flex items-center justify-end gap-1">
            <Button
              size="sm"
              variant="ghost"
              loading={verifyingId === row.id}
              aria-label={translate(locale, 'xwhmServer.serverNodes.checkChannel')}
              onClick={() => void handleVerifyNode(row)}
            >
              <CheckCircle2 className="size-4" />
            </Button>
            <Button
              size="sm"
              variant="ghost"
              onClick={() => {
                setEditingNode(row)
                setEditLabel(row.label)
                setEditRole(row.role)
                setEditFingerprint(verificationMap[row.id]?.observedFingerprint ?? '')
                setEditRevision(data?.savedRevision ?? '')
              }}
            >
              {t('common.edit')}
            </Button>
            <Button
              size="sm"
              variant="ghost"
              aria-label={translate(locale, 'xwhmServer.serverNodes.unlink')}
              onClick={() => setUnlinkTarget(row)}
            >
              <Trash2 className="size-4" />
            </Button>
          </div>
        ),
      },
    ],
    [locale, t, verificationMap, verifyingId, data?.savedRevision],
  )

  const nodes = data?.config.nodes ?? []

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state={data?.channel.verification === 'unavailable' ? 'host-gated' : capabilityState} />}
        primaryAction={{
          label: translate(locale, 'xwhmServer.serverNodes.linkRemoteNode'),
          icon: <Link2 className="size-4" />,
          onClick: () => setLinkDrawerOpen(true),
          disabled: loading,
        }}
        secondaryActions={[
          {
            id: 'create-invite',
            label: translate(locale, 'xwhmServer.serverNodes.generateLinkCode'),
            icon: <KeyRound className="size-4" />,
            onSelect: () => void handleCreateInvitation(),
            disabled: loading || creatingInvite,
          },
          {
            id: 'refresh',
            label: t('common.refresh'),
            icon: <RefreshCw className="size-4" />,
            onSelect: () => void loadNodes(),
          },
        ]}
      />

      <Tabs
        items={[
          {
            value: 'nodes',
            label: translate(locale, 'xwhmServer.serverNodes.linkedServers'),
            content: loading ? (
              <Skeleton heightClass="h-56" />
            ) : error ? (
              <ErrorState
                message={error.message}
                unknownOutcome={error.unknownOutcome}
                onRetry={() => void loadNodes()}
              />
            ) : (
              <div className="space-y-6">
                <DataTable
                  rows={[...nodes]}
                  columns={columns}
                  getRowId={(r) => r.id}
                  getRowLabel={(r) => r.label}
                  searchable
                  searchPlaceholder={translate(locale, 'xwhmServer.serverNodes.filterLinkedNodes')}
                  searchMatcher={(r, q) =>
                    r.label.toLowerCase().includes(q)
                    || r.hostname.toLowerCase().includes(q)
                    || r.role.toLowerCase().includes(q)
                  }
                  emptyTitle={translate(locale, 'xwhmServer.serverNodes.noLinkedServerNodes')}
                  emptyDescription={translate(locale, 'xwhmServer.serverNodes.generateOnetimeLinkCodePeer')}
                  emptyAction={
                    <Button variant="primary" onClick={() => setLinkDrawerOpen(true)}>
                      {translate(locale, 'xwhmServer.serverNodes.linkRemoteNode')}
                    </Button>
                  }
                />

                <StatStrip
                  items={[
                    {
                      id: 'topology',
                      label: translate(locale, 'xwhmServer.serverNodes.clusterMode'),
                      value: data?.singleNode
                        ? translate(locale, 'xwhmServer.serverNodes.singleServer')
                        : translate(locale, 'xwhmServer.serverNodes.linkedCluster'),
                      helper: data?.thisServer.hostname ?? data?.thisServer.id ?? '—',
                    },
                    {
                      id: 'linked-count',
                      label: translate(locale, 'xwhmServer.serverNodes.linkedPeerNodes'),
                      value: formatCount(nodes.length, locale),
                    },
                    {
                      id: 'invitations',
                      label: translate(locale, 'xwhmServer.serverNodes.activeLinkCodes'),
                      value: formatCount(data?.invitations.active ?? 0, locale),
                      helper: data?.invitations.expiresAt ? formatTimestamp(data.invitations.expiresAt, locale) : undefined,
                    },
                    {
                      id: 'channel-check',
                      label: translate(locale, 'xwhmServer.serverNodes.peerChannel'),
                      value: data?.channel.verification === 'available'
                        ? translate(locale, 'xwhmServer.serverNodes.available')
                        : translate(locale, 'xwhmServer.serverNodes.unavailable'),
                      badge: {
                        tone: data?.channel.verification === 'available' ? 'ok' : 'warn',
                        label: stateLabel(locale, data?.channel.verification ?? 'unavailable'),
                      },
                    },
                  ]}
                />

                <Card>
                  <CardHeader
                    title={translate(locale, 'xwhmServer.serverNodes.localNodeIdentity')}
                    actions={<Server className="size-4 text-text-2" />}
                  />
                  <CardBody className="grid grid-cols-1 sm:grid-cols-2 gap-4 text-[14px]">
                    <div>
                      <div className="text-text-2 text-[13px]">{translate(locale, 'xwhmServer.common.hostname')}</div>
                      <div className="font-mono"><Bdi>{data?.thisServer.hostname ?? '—'}</Bdi></div>
                    </div>
                    <div>
                      <div className="text-text-2 text-[13px]">{translate(locale, 'xwhmServer.serverNodes.nodeIdentifier')}</div>
                      <div className="font-mono"><Bdi>{data?.thisServer.id ?? '—'}</Bdi></div>
                    </div>
                    {data?.channel.reason ? (
                      <div className="sm:col-span-2 text-[13px] text-text-2">{reasonText(data.channel.reason, locale)}</div>
                    ) : null}
                  </CardBody>
                </Card>
              </div>
            ),
          },
          {
            value: 'settings',
            label: translate(locale, 'xwhmServer.serverNodes.sharedSettings'),
            content: <ConfigCluster />,
          },
        ]}
      />

      <Drawer
        open={linkDrawerOpen}
        onOpenChange={setLinkDrawerOpen}
        title={translate(locale, 'xwhmServer.serverNodes.linkPeerXpanelNode')}
        footer={
          <div className="flex items-center justify-end gap-2">
            <Button variant="ghost" onClick={() => setLinkDrawerOpen(false)}>{t('common.cancel')}</Button>
            <Button
              variant="primary"
              leadingIcon={<Plus className="size-4" />}
              loading={linking}
              onClick={() => void handleLinkNode()}
            >
              {translate(locale, 'xwhmServer.serverNodes.linkNode')}
            </Button>
          </div>
        }
      >
        <div className="ds-form">
          <Field
            label={translate(locale, 'xwhmServer.serverNodes.invitationLinkCode')}
            required
            hint={translate(locale, 'xwhmServer.serverNodes.generatedRemoteXwhmServerNodes')}
          >
            {({ id }) => (
              <Input
                id={id}
                technicalLtr
                value={joinCode}
                onChange={(e) => setJoinCode(e.target.value)}
              />
            )}
          </Field>

          <Field label={translate(locale, 'xwhmServer.serverNodes.displayLabel')} required>
            {({ id }) => (
              <Input
                id={id}
                value={joinLabel}
                onChange={(e) => setJoinLabel(e.target.value)}
                placeholder={translate(locale, 'xwhmServer.serverNodes.euwestmail1')}
              />
            )}
          </Field>

          <Field label={translate(locale, 'xwhmServer.serverNodes.assignedClusterRole')}>
            {({ id }) => (
              <Select
                id={id}
                value={joinRole}
                onValueChange={(v) => setJoinRole(v as NodeRole)}
                options={roleOptions}
              />
            )}
          </Field>
        </div>
      </Drawer>

      <Drawer
        open={editingNode !== null}
        onOpenChange={(open) => {
          if (!open) setEditingNode(null)
        }}
        title={translate(locale, 'xwhmServer.serverNodes.updateLinkedNode')}
        footer={
          <div className="flex items-center justify-end gap-2">
            <Button variant="ghost" onClick={() => setEditingNode(null)}>{t('common.cancel')}</Button>
            <Button variant="primary" loading={savingEdit} onClick={() => void handleSaveEdit()}>
              {t('common.save')}
            </Button>
          </div>
        }
      >
        <div className="ds-form">
          <Field label={translate(locale, 'xwhmServer.serverNodes.displayLabel')} required>
            {({ id }) => <Input id={id} value={editLabel} onChange={(e) => setEditLabel(e.target.value)} />}
          </Field>
          <Field label={translate(locale, 'xwhmServer.serverNodes.assignedRole')}>
            {({ id }) => (
              <Select
                id={id}
                value={editRole}
                onValueChange={(v) => setEditRole(v as NodeRole)}
                options={roleOptions}
              />
            )}
          </Field>
          <Field
            label={translate(locale, 'xwhmServer.serverNodes.newCertificateFingerprint')}
            hint={translate(locale, 'xwhmServer.serverNodes.sha256CertificateNodePresentsNow')}
          >
            {({ id }) => (
              <Input
                id={id}
                technicalLtr
                value={editFingerprint}
                onChange={(e) => setEditFingerprint(e.target.value)}
              />
            )}
          </Field>
        </div>
      </Drawer>

      <Dialog
        open={invitationResult !== null}
        onOpenChange={(open) => {
          if (!open) setInvitationResult(null)
        }}
        title={translate(locale, 'xwhmServer.serverNodes.nodeLinkCodeCreated')}
        footer={
          <Button variant="primary" onClick={() => setInvitationResult(null)}>
            {t('common.close')}
          </Button>
        }
      >
        <div className="space-y-3 text-[14px]">
          <p className="text-text-2">
            {translate(locale, 'xwhmServer.serverNodes.enterShortlivedCodeOtherXpanel')}
          </p>
          <pre dir="ltr" className="ds-code text-[13px] break-all whitespace-pre-wrap">
            {invitationResult?.code ?? ''}
          </pre>
          <p className="text-[12px] text-text-2">
            {translate(locale, 'xwhmServer.serverNodes.expires')} {formatTimestamp(invitationResult?.expiresAt, locale)}
          </p>
        </div>
      </Dialog>

      <ConfirmDialog
        reversible={false}
        open={unlinkTarget !== null}
        onOpenChange={(open) => {
          if (!open) setUnlinkTarget(null)
        }}
        title={translate(locale, 'xwhmServer.serverNodes.unlinkServerNode')}
        description={translate(locale, 'xwhmServer.serverNodes.twoServersStopWorkingTogether')}
        targetLabel={unlinkTarget?.label ?? ''}
        confirmLabel={translate(locale, 'xwhmServer.serverNodes.unlinkNode')}
        destructive
        onConfirm={async () => {
          if (unlinkTarget) await unlink(unlinkTarget, false)
        }}
      />
      <ConfirmDialog
        reversible={false}
        open={forceTarget !== null}
        onOpenChange={(open) => {
          if (!open) setForceTarget(null)
        }}
        title={translate(locale, 'xwhmServer.serverNodes.peerCouldNotTold')}
        description={translate(locale, 'xwhmServer.serverNodes.peerDidNotAnswerUnlinked')}
        targetLabel={forceTarget?.label ?? ''}
        confirmLabel={translate(locale, 'xwhmServer.serverNodes.unlinkHereOnly')}
        destructive
        onConfirm={async () => {
          if (forceTarget) await unlink(forceTarget, true)
        }}
      />
    </div>
  )
}
