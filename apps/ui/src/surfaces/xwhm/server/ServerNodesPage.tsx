import { CheckCircle2, KeyRound, Link2, Plus, RefreshCw, Server, Trash2 } from 'lucide-react'
import { useCallback, useEffect, useMemo, useState } from 'react'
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
  StatusBadge,
  useToast,
  type DataTableColumn,
} from '../../../components/index.ts'
import { apiDelete, apiGet, apiPatch, apiPost } from '../../../lib/api-client.ts'
import {
  bi,
  extractErrorInfo,
  formatCount,
  formatTimestamp,
  usePageIdentity,
  type WorkspacePageProps,
} from './shared.tsx'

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

export default function ServerNodesPage(props: WorkspacePageProps) {
  const { locale, t, pageTitle, breadcrumbs, capabilityState } = usePageIdentity(props)
  const { pushToast } = useToast()

  const [loading, setLoading] = useState(true)
  const [error, setError] = useState<{ message: string; unknownOutcome: boolean } | null>(null)
  const [data, setData] = useState<NodesResponse | null>(null)
  const [verificationMap, setVerificationMap] = useState<Record<string, { status: string; reason: string | null }>>({})

  const [linkDrawerOpen, setLinkDrawerOpen] = useState(false)
  const [joinCode, setJoinCode] = useState('')
  const [joinLabel, setJoinLabel] = useState('')
  const [joinRole, setJoinRole] = useState<NodeRole>('all')
  const [linking, setLinking] = useState(false)

  const [editingNode, setEditingNode] = useState<ManagedNodeRow | null>(null)
  const [editLabel, setEditLabel] = useState('')
  const [editRole, setEditRole] = useState<NodeRole>('all')
  const [savingEdit, setSavingEdit] = useState(false)

  const [invitationResult, setInvitationResult] = useState<{ code: string; expiresAt: string } | null>(null)
  const [creatingInvite, setCreatingInvite] = useState(false)
  const [verifyingId, setVerifyingId] = useState<string | null>(null)
  const [unlinkTarget, setUnlinkTarget] = useState<ManagedNodeRow | null>(null)

  const roleOptions = useMemo(
    () => [
      { value: 'all', label: bi(locale, 'All roles (full node)', 'جميع الأدوار (عقدة كاملة)') },
      { value: 'web', label: bi(locale, 'Web hosting node', 'عقدة استضافة الويب') },
      { value: 'dns', label: bi(locale, 'DNS cluster node', 'عقدة DNS') },
      { value: 'mail', label: bi(locale, 'Mail relay / MX node', 'عقدة البريد') },
      { value: 'db', label: bi(locale, 'Database node', 'عقدة قواعد البيانات') },
    ],
    [locale],
  )

  const loadNodes = useCallback(async () => {
    setLoading(true)
    setError(null)
    try {
      const res = await apiGet<NodesResponse>('/api/server/nodes')
      setData(res)
    } catch (err) {
      setError(extractErrorInfo(err, locale))
    } finally {
      setLoading(false)
    }
  }, [locale])

  useEffect(() => {
    void loadNodes()
  }, [loadNodes])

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
        title: bi(locale, 'Could not generate link code', 'تعذر إنشاء رمز الربط'),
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
        title: bi(locale, 'Link code and node label are required', 'رمز الربط وتسمية العقدة مطلوبان'),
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
        title: bi(locale, 'Server node linked', 'تم ربط عقدة الخادم'),
      })
      await loadNodes()
    } catch (err) {
      const parsed = extractErrorInfo(err, locale)
      pushToast({
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
        title: bi(locale, 'Node link failed', 'فشل ربط العقدة'),
        description: parsed.message,
      })
    } finally {
      setLinking(false)
    }
  }

  const handleVerifyNode = async (node: ManagedNodeRow) => {
    setVerifyingId(node.id)
    try {
      const res = await apiPost<{ id: string; enrollment: 'verified' | 'unreachable'; reason: string | null }>(
        '/api/server/nodes/verify',
        { id: node.id },
      )
      setVerificationMap((prev) => ({
        ...prev,
        [node.id]: { status: res.enrollment, reason: res.reason },
      }))
      pushToast({
        tone: res.enrollment === 'verified' ? 'ok' : 'warn',
        title: res.enrollment === 'verified'
          ? bi(locale, 'Peer channel verified', 'تم التحقق من قناة النظير')
          : bi(locale, 'Peer node unreachable', 'تعذر الوصول إلى العقدة'),
        description: res.reason ?? undefined,
      })
    } catch (err) {
      const parsed = extractErrorInfo(err, locale)
      pushToast({
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
        title: bi(locale, 'Verification check failed', 'فشل فحص التحقق'),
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
        expectedSavedRevision: data.savedRevision,
        label: editLabel.trim(),
        role: editRole,
      })
      setEditingNode(null)
      pushToast({
        tone: 'ok',
        title: bi(locale, 'Node updated', 'تم تحديث العقدة'),
      })
      await loadNodes()
    } catch (err) {
      const parsed = extractErrorInfo(err, locale)
      pushToast({
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
        title: bi(locale, 'Failed to update node', 'تعذر تحديث العقدة'),
        description: parsed.message,
      })
    } finally {
      setSavingEdit(false)
    }
  }

  const handleUnlink = async () => {
    if (!unlinkTarget || !data) return
    await apiDelete(`/api/server/nodes/${encodeURIComponent(unlinkTarget.id)}`, {
      expectedSavedRevision: data.savedRevision,
    })
    pushToast({
      tone: 'ok',
      title: bi(locale, 'Node unlinked', 'تم إلغاء ربط العقدة'),
    })
    await loadNodes()
  }

  const columns = useMemo<DataTableColumn<ManagedNodeRow>[]>(
    () => [
      {
        id: 'label',
        header: bi(locale, 'Node', 'العقدة'),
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
        header: bi(locale, 'Role', 'الدور'),
        mobileRole: 'secondary',
        cell: (row) => <StatusBadge tone="info" label={row.role.toUpperCase()} />,
      },
      {
        id: 'fingerprint',
        header: bi(locale, 'TLS fingerprint', 'بصمة TLS'),
        cell: (row) => (
          <span className="font-mono text-[12px] text-text-2">
            <Bdi>{row.fingerprint.slice(0, 16)}…</Bdi>
          </span>
        ),
      },
      {
        id: 'status',
        header: bi(locale, 'Channel', 'القناة'),
        mobileRole: 'metric',
        cell: (row) => {
          const v = verificationMap[row.id]
          if (!v) {
            return <span className="text-[13px] text-text-2"><Bdi>{row.version}</Bdi></span>
          }
          return (
            <StatusBadge
              tone={v.status === 'verified' ? 'ok' : 'warn'}
              label={v.status === 'verified' ? bi(locale, 'Verified', 'متحقق') : bi(locale, 'Unreachable', 'غير متصل')}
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
              }}
            >
              {t('common.edit')}
            </Button>
            <Button
              size="sm"
              variant="ghost"
              aria-label={bi(locale, 'Unlink', 'إلغاء الربط')}
              onClick={() => setUnlinkTarget(row)}
            >
              <Trash2 className="size-4" />
            </Button>
          </div>
        ),
      },
    ],
    [locale, t, verificationMap, verifyingId],
  )

  const nodes = data?.config.nodes ?? []

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state={capabilityState} />}
        primaryAction={{
          label: bi(locale, 'Link remote node', 'ربط عقدة بعيدة'),
          icon: <Link2 className="size-4" />,
          onClick: () => setLinkDrawerOpen(true),
          disabled: loading,
        }}
        secondaryActions={[
          {
            id: 'create-invite',
            label: bi(locale, 'Generate link code', 'إنشاء رمز ربط'),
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

      {loading ? (
        <Skeleton heightClass="h-56" />
      ) : error ? (
        <ErrorState
          message={error.message}
          unknownOutcome={error.unknownOutcome}
          onRetry={() => void loadNodes()}
        />
      ) : (
        <div className="space-y-6">
          <StatStrip
            items={[
              {
                id: 'topology',
                label: bi(locale, 'Cluster mode', 'وضع العنقود'),
                value: data?.singleNode
                  ? bi(locale, 'Single server', 'خادم منفرد')
                  : bi(locale, 'Linked cluster', 'عنقود مرتبط'),
                helper: data?.thisServer.hostname ?? data?.thisServer.id ?? '—',
              },
              {
                id: 'linked-count',
                label: bi(locale, 'Linked peer nodes', 'العقد النظيرة المرتبطة'),
                value: formatCount(nodes.length, locale),
              },
              {
                id: 'invitations',
                label: bi(locale, 'Active link codes', 'رموز الربط النشطة'),
                value: formatCount(data?.invitations.active ?? 0, locale),
                helper: data?.invitations.expiresAt ? formatTimestamp(data.invitations.expiresAt, locale) : undefined,
              },
              {
                id: 'channel-check',
                label: bi(locale, 'Peer channel', 'قناة النظراء'),
                value: data?.channel.verification === 'available'
                  ? bi(locale, 'Available', 'متاحة')
                  : bi(locale, 'Unavailable', 'غير متاحة'),
                badge: {
                  tone: data?.channel.verification === 'available' ? 'ok' : 'warn',
                  label: data?.channel.verification ?? 'unavailable',
                },
              },
            ]}
          />

          <DataTable
            rows={[...nodes]}
            columns={columns}
            getRowId={(r) => r.id}
            getRowLabel={(r) => r.label}
            searchable
            searchPlaceholder={bi(locale, 'Filter linked nodes…', 'تصفية العقد المرتبطة…')}
            searchMatcher={(r, q) =>
              r.label.toLowerCase().includes(q)
              || r.hostname.toLowerCase().includes(q)
              || r.role.toLowerCase().includes(q)
            }
            emptyTitle={bi(locale, 'No linked server nodes', 'لا توجد عقد خوادم مرتبطة')}
            emptyDescription={bi(
              locale,
              'Generate a one-time link code on the peer server, or link an existing peer using its invitation code.',
              'أنشئ رمز ربط لمرة واحدة على الخادم النظير، أو اربط عقدة قائمة باستخدام رمز الدعوة.',
            )}
            emptyAction={
              <Button variant="primary" onClick={() => setLinkDrawerOpen(true)}>
                {bi(locale, 'Link remote node', 'ربط عقدة بعيدة')}
              </Button>
            }
          />

          <Card>
            <CardHeader
              title={bi(locale, 'Local node identity', 'هوية العقدة المحلية')}
              actions={<Server className="size-4 text-text-2" />}
            />
            <CardBody className="grid grid-cols-1 sm:grid-cols-2 gap-4 text-[14px]">
              <div>
                <div className="text-text-2 text-[13px]">{bi(locale, 'Hostname', 'اسم المضيف')}</div>
                <div className="font-mono"><Bdi>{data?.thisServer.hostname ?? '—'}</Bdi></div>
              </div>
              <div>
                <div className="text-text-2 text-[13px]">{bi(locale, 'Node identifier', 'معرّف العقدة')}</div>
                <div className="font-mono"><Bdi>{data?.thisServer.id ?? '—'}</Bdi></div>
              </div>
              {data?.channel.reason ? (
                <div className="sm:col-span-2 text-[13px] text-text-2">{data.channel.reason}</div>
              ) : null}
            </CardBody>
          </Card>
        </div>
      )}

      <Drawer
        open={linkDrawerOpen}
        onOpenChange={setLinkDrawerOpen}
        title={bi(locale, 'Link a peer xPanel node', 'ربط عقدة xPanel نظيرة')}
        footer={
          <div className="flex items-center justify-end gap-2">
            <Button variant="ghost" onClick={() => setLinkDrawerOpen(false)}>{t('common.cancel')}</Button>
            <Button
              variant="primary"
              leadingIcon={<Plus className="size-4" />}
              loading={linking}
              onClick={() => void handleLinkNode()}
            >
              {bi(locale, 'Link node', 'ربط العقدة')}
            </Button>
          </div>
        }
      >
        <div className="ds-form">
          <Field
            label={bi(locale, 'Invitation link code', 'رمز دعوة الربط')}
            required
            hint={bi(
              locale,
              'Generated on the remote xWHM Server Nodes screen.',
              'يُنشأ من شاشة عقد الخادم على الخادم البعيد.',
            )}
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

          <Field label={bi(locale, 'Display label', 'التسمية الظاهرة')} required>
            {({ id }) => (
              <Input
                id={id}
                value={joinLabel}
                onChange={(e) => setJoinLabel(e.target.value)}
                placeholder={bi(locale, 'eu-west-mail-1', 'عقدة البريد الأوروبية')}
              />
            )}
          </Field>

          <Field label={bi(locale, 'Assigned cluster role', 'الدور المعين في العنقود')}>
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
        title={bi(locale, 'Update linked node', 'تحديث العقدة المرتبطة')}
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
          <Field label={bi(locale, 'Display label', 'التسمية الظاهرة')} required>
            {({ id }) => <Input id={id} value={editLabel} onChange={(e) => setEditLabel(e.target.value)} />}
          </Field>
          <Field label={bi(locale, 'Assigned role', 'الدور المعين')}>
            {({ id }) => (
              <Select
                id={id}
                value={editRole}
                onValueChange={(v) => setEditRole(v as NodeRole)}
                options={roleOptions}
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
        title={bi(locale, 'Node link code created', 'تم إنشاء رمز ربط العقدة')}
        footer={
          <Button variant="primary" onClick={() => setInvitationResult(null)}>
            {t('common.close')}
          </Button>
        }
      >
        <div className="space-y-3 text-[14px]">
          <p className="text-text-2">
            {bi(
              locale,
              'Enter this short-lived code on the other xPanel server to establish pinned mutual TLS trust.',
              'أدخل هذا الرمز قصير الصلاحية في خادم xPanel الآخر لإنشاء ثقة متبادلة مثبتة.',
            )}
          </p>
          <pre dir="ltr" className="ds-code text-[13px] break-all whitespace-pre-wrap">
            {invitationResult?.code ?? ''}
          </pre>
          <p className="text-[12px] text-text-2">
            {bi(locale, 'Expires at:', 'ينتهي في:')} {formatTimestamp(invitationResult?.expiresAt, locale)}
          </p>
        </div>
      </Dialog>

      <ConfirmDialog
        open={unlinkTarget !== null}
        onOpenChange={(open) => {
          if (!open) setUnlinkTarget(null)
        }}
        title={bi(locale, 'Unlink server node', 'إلغاء ربط عقدة الخادم')}
        description={bi(
          locale,
          `Revoke mutual credentials and remove "${unlinkTarget?.label ?? ''}" from this server?`,
          `هل تريد إلغاء بيانات الاعتماد المتبادلة وإزالة "${unlinkTarget?.label ?? ''}" من هذا الخادم؟`,
        )}
        confirmLabel={bi(locale, 'Unlink node', 'إلغاء الربط')}
        destructive
        onConfirm={handleUnlink}
      />
    </div>
  )
}
