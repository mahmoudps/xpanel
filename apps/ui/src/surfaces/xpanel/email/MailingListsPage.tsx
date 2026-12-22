import { Check, KeyRound, Plus, RefreshCw, Shield, Trash2, Users, XCircle } from 'lucide-react'
import { useMemo, useState } from 'react'
import { ActionMenu } from '../../../components/ActionMenu.tsx'
import { Button } from '../../../components/Button.tsx'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { DataTable, type DataTableColumn } from '../../../components/DataTable.tsx'
import { Drawer } from '../../../components/Drawer.tsx'
import { EmptyState } from '../../../components/EmptyState.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Field } from '../../../components/Field.tsx'
import { Input } from '../../../components/Input.tsx'
import { Select } from '../../../components/Select.tsx'
import { TableSkeleton } from '../../../components/Skeleton.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { Switch } from '../../../components/Switch.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { apiDelete, apiGet, apiPost, apiPut } from '../../../lib/api-client.ts'
import { formatBytes, formatDateTime, formatNumber } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import {
  ApplicationBadge,
  EmailPageShell,
  extractDomainList,
  getErrorDetail,
  LtrCode,
  useEmailTx,
} from './shared.tsx'
import type { DomainItem, WorkspacePageProps } from './types.ts'

interface MailingListRecord {
  readonly id: string
  readonly accountId: string | null
  readonly name: string
  readonly domain: string
  readonly address: string
  readonly members: readonly string[]
  readonly moderation: 'open' | 'members' | 'moderated'
  readonly archiveEnabled: boolean
  readonly selfSubscription?: 'open' | 'closed'
  readonly createdAt: string
}

interface ListDeliveryRow {
  readonly address: string
  readonly members: number
  readonly state: string
}

interface ListPolicy {
  readonly moderators: readonly string[]
  readonly moderatedMembers: readonly string[]
  readonly maxMessageBytes: number
  readonly blockAutomated: boolean
}

interface ListModerationView {
  readonly id: string
  readonly address: string
  readonly members: readonly string[]
  readonly moderation: 'open' | 'members' | 'moderated'
  readonly selfSubscription: 'open' | 'closed'
  readonly policy: ListPolicy
  readonly revision: string
  readonly gated: boolean
}

interface HeldQueueRow {
  readonly id: string
  readonly at: string
  readonly from: string
  readonly subject: string
  readonly size: number
  readonly reason: string
}

export function MailingListsPage(props: WorkspacePageProps) {
  const { t } = useI18n()
  const { locale, tx } = useEmailTx()
  const { pushToast } = useToast()

  const { data, loading, error: loadError, reload: loadLists } = useLiveResource(async (signal) => {
    const [mlRes, domRes, tools] = await Promise.all([
      apiGet<{ mailingLists?: MailingListRecord[] }>('/api/mail/mailing-lists', { signal }),
      apiGet<unknown>('/api/domains', { signal }),
      apiGet<{ lists?: ListDeliveryRow[]; compositeRevision?: string }>('/api/account/mailx/mail-tools/lists', { signal })
        .then(view => ({ view, failure: null }), (failure: unknown) => ({ view: null, failure })),
    ])
    const toolsRes = tools.view
    const deliveryMap: Record<string, ListDeliveryRow> = {}
    for (const item of toolsRes?.lists ?? []) {
      deliveryMap[item.address.toLowerCase()] = item
    }
    return {
      lists: Array.isArray(mlRes.mailingLists) ? mlRes.mailingLists : [],
      domains: extractDomainList(domRes),
      deliveryMap,
      deliveryFailure: tools.failure,
      compositeRevision: typeof toolsRes?.compositeRevision === 'string' ? toolsRes.compositeRevision : '',
    }
  }, { topics: ['state', 'job'] })
  const error = useMemo(
    () => (loadError ? getErrorDetail(loadError, t('states.errorDefaultBody')) : null),
    [loadError, t],
  )
  const deliveryError = useMemo(
    () => (data?.deliveryFailure ? getErrorDetail(data.deliveryFailure, t('states.errorDefaultBody')) : null),
    [data, t],
  )
  const lists = useMemo<MailingListRecord[]>(() => data?.lists ?? [], [data])
  const domains = useMemo<DomainItem[]>(() => data?.domains ?? [], [data])
  const deliveryMap = useMemo<Record<string, ListDeliveryRow>>(() => data?.deliveryMap ?? {}, [data])
  const compositeRevision = data?.compositeRevision ?? ''

  // Create drawer
  const [createOpen, setCreateOpen] = useState(false)
  const [createName, setCreateName] = useState('')
  const [createDomainChoice, setCreateDomain] = useState('')
  const createDomain = createDomainChoice || (domains[0]?.name ?? '')
  const [createModeration, setCreateModeration] = useState<'members' | 'open' | 'moderated'>('members')
  const [createSelfSub, setCreateSelfSub] = useState<'closed' | 'open'>('closed')
  const [createArchive, setCreateArchive] = useState(true)
  const [createMembers, setCreateMembers] = useState('')
  const [createPending, setCreatePending] = useState(false)
  const [createError, setCreateError] = useState<string | null>(null)

  // Moderation & Subscribers drawer
  const [modList, setModList] = useState<MailingListRecord | null>(null)
  const [modLoading, setModLoading] = useState(false)
  const [modError, setModError] = useState<string | null>(null)
  const [modData, setModData] = useState<ListModerationView | null>(null)
  const [modPostMode, setModPostMode] = useState<'open' | 'members' | 'moderated'>('members')
  const [modSelfSub, setModSelfSub] = useState<'open' | 'closed'>('closed')
  const [modModerators, setModModerators] = useState('')
  const [modModeratedMembers, setModModeratedMembers] = useState('')
  const [modMaxBytes, setModMaxBytes] = useState('10485760')
  const [modBlockAuto, setModBlockAuto] = useState(true)
  const [modSavePending, setModSavePending] = useState(false)
  const [queueRows, setQueueRows] = useState<HeldQueueRow[] | null>(null)
  const [queueLoading, setQueueLoading] = useState(false)

  // Password drawer
  const [pwTarget, setPwTarget] = useState<MailingListRecord | null>(null)
  const [pwValue, setPwValue] = useState('')
  const [pwPending, setPwPending] = useState(false)
  const [pwError, setPwError] = useState<string | null>(null)

  // Delete dialog
  const [deleteTarget, setDeleteTarget] = useState<MailingListRecord | null>(null)

  const handleCreateList = async (e: React.FormEvent) => {
    e.preventDefault()
    if (createPending) return
    const members = createMembers
      .split(/[\n,;]+/)
      .map(s => s.trim().toLowerCase())
      .filter(Boolean)
    setCreatePending(true)
    setCreateError(null)
    try {
      await apiPost('/api/mail/mailing-lists', {
        name: createName.trim().toLowerCase(),
        domain: createDomain,
        members,
        moderation: createModeration,
        selfSubscription: createSelfSub,
        archiveEnabled: createArchive,
      })
      pushToast({
        title: tx('Mailing list created', 'تم إنشاء القائمة البريدية'),
        description: `${createName.trim().toLowerCase()}@${createDomain}`,
        tone: 'ok',
      })
      setCreateOpen(false)
      setCreateName('')
      setCreateMembers('')
      await loadLists()
    } catch (err) {
      setCreateError(getErrorDetail(err, t('states.errorDefaultBody')).message)
    } finally {
      setCreatePending(false)
    }
  }

  const openModeration = async (list: MailingListRecord) => {
    setModList(list)
    setModLoading(true)
    setModError(null)
    setModData(null)
    setQueueRows(null)
    try {
      const data = await apiGet<ListModerationView>(
        `/api/mail/mailing-lists/${encodeURIComponent(list.id)}/moderation`,
      )
      setModData(data)
      setModPostMode(data.moderation)
      setModSelfSub(data.selfSubscription)
      setModModerators(data.policy.moderators.join('\n'))
      setModModeratedMembers(data.policy.moderatedMembers.join('\n'))
      setModMaxBytes(String(data.policy.maxMessageBytes))
      setModBlockAuto(data.policy.blockAutomated)
    } catch (err) {
      setModError(getErrorDetail(err, t('states.errorDefaultBody')).message)
    } finally {
      setModLoading(false)
    }
  }

  const handleSaveModeration = async (e: React.FormEvent) => {
    e.preventDefault()
    if (!modList || !modData || modSavePending) return
    setModSavePending(true)
    setModError(null)
    try {
      const parseAddrs = (raw: string) =>
        raw.split(/[\n,;]+/).map(s => s.trim().toLowerCase()).filter(Boolean)
      const updated = await apiPut<ListModerationView>(
        `/api/mail/mailing-lists/${encodeURIComponent(modList.id)}/moderation`,
        {
          moderation: modPostMode,
          selfSubscription: modSelfSub,
          expectedRevision: modData.revision,
          policy: {
            moderators: parseAddrs(modModerators),
            moderatedMembers: parseAddrs(modModeratedMembers),
            maxMessageBytes: Math.max(1024, Math.round(Number(modMaxBytes) || 10485760)),
            blockAutomated: modBlockAuto,
          },
        },
      )
      setModData(updated)
      pushToast({
        title: tx('List policy saved', 'تم حفظ سياسة القائمة'),
        description: modList.address,
        tone: 'ok',
      })
      await loadLists()
    } catch (err) {
      setModError(getErrorDetail(err, t('states.errorDefaultBody')).message)
    } finally {
      setModSavePending(false)
    }
  }

  const loadHeldQueue = async () => {
    if (!modList) return
    setQueueLoading(true)
    try {
      const res = await apiPost<{ rows?: HeldQueueRow[] }>(
        `/api/mail/mailing-lists/${encodeURIComponent(modList.id)}/moderation/queue`,
        { op: 'queue', args: {} },
      )
      setQueueRows(Array.isArray(res.rows) ? res.rows : [])
    } catch (err) {
      setModError(getErrorDetail(err, tx('Queue requires an active host agent.', 'تتطلب مراجعة قائمة الانتظار وكيل خادم متصل.')).message)
    } finally {
      setQueueLoading(false)
    }
  }

  const handleQueueDecision = async (messageId: string, action: 'approve' | 'reject' | 'discard') => {
    if (!modList) return
    try {
      await apiPost(`/api/mail/mailing-lists/${encodeURIComponent(modList.id)}/moderation/queue`, {
        op: 'act',
        args: { action, ids: [messageId] },
      })
      pushToast({ title: tx('Moderation action applied', 'تم تطبيق إجراء الإشراف'), tone: 'ok' })
      await loadHeldQueue()
    } catch (err) {
      setModError(getErrorDetail(err, t('states.errorDefaultBody')).message)
    }
  }

  const handleSavePassword = async (e: React.FormEvent) => {
    e.preventDefault()
    if (!pwTarget || pwPending) return
    setPwPending(true)
    setPwError(null)
    try {
      await apiPut(`/api/mail/mailing-lists/${encodeURIComponent(pwTarget.id)}/password`, {
        password: pwValue,
      })
      pushToast({
        title: tx('List administrator password set', 'تم تعيين كلمة مرور مدير القائمة'),
        description: pwTarget.address,
        tone: 'ok',
      })
      setPwTarget(null)
      setPwValue('')
    } catch (err) {
      setPwError(getErrorDetail(err, t('states.errorDefaultBody')).message)
    } finally {
      setPwPending(false)
    }
  }

  const handleApplyDelivery = async () => {
    if (!compositeRevision) return
    try {
      await apiPost('/api/account/mailx/mail-tools/lists', { expectedRevision: compositeRevision })
      pushToast({ title: tx('Mailing list routing applied', 'تم تطبيق توجيه القوائم البريدية'), tone: 'ok' })
      await loadLists()
    } catch (err) {
      pushToast({
        title: tx('Could not apply routing', 'تعذر تطبيق التوجيه'),
        description: getErrorDetail(err, t('states.errorDefaultBody')).message,
        tone: 'bad',
      })
    }
  }

  const columns = useMemo<DataTableColumn<MailingListRecord>[]>(() => [
    {
      id: 'address',
      header: tx('List address', 'عنوان القائمة'),
      sortValue: row => row.address,
      mobileRole: 'primary',
      cell: row => (
        <div className="space-y-0.5">
          <div className="font-medium text-text break-all"><LtrCode>{row.address}</LtrCode></div>
          <div className="text-[12px] text-muted">{row.name}</div>
        </div>
      ),
    },
    {
      id: 'members',
      header: tx('Subscribers', 'المشتركون'),
      numeric: true,
      sortValue: row => row.members.length,
      mobileRole: 'metric',
      cell: row => <span className="tabular-nums font-medium">{formatNumber(row.members.length, locale)}</span>,
    },
    {
      id: 'moderation',
      header: tx('Posting policy', 'سياسة النشر'),
      sortValue: row => row.moderation,
      mobileRole: 'secondary',
      cell: row => (
        <StatusBadge
          tone={row.moderation === 'open' ? 'info' : row.moderation === 'moderated' ? 'warn' : 'neutral'}
          label={
            row.moderation === 'open'
              ? tx('Open', 'مفتوحة')
              : row.moderation === 'moderated'
                ? tx('Moderated', 'خاضعة للإشراف')
                : tx('Members only', 'للأعضاء فقط')
          }
        />
      ),
    },
    {
      id: 'delivery',
      header: tx('Delivery', 'التسليم'),
      cell: row => {
        if (deliveryError) return <StatusBadge tone="neutral" label={t('states.unavailable')} />
        const delivery = deliveryMap[row.address.toLowerCase()]
        return <ApplicationBadge state={delivery?.state ?? 'pending'} />
      },
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: row => (
        <div className="flex items-center justify-end gap-2">
          <Button
            variant="secondary"
            size="sm"
            leadingIcon={<Users className="size-3.5" />}
            onClick={() => {
              void openModeration(row)
            }}
          >
            {tx('Manage', 'إدارة')}
          </Button>
          <ActionMenu
            items={[
              {
                id: 'moderation',
                label: tx('Subscribers & moderation', 'المشتركون والإشراف'),
                icon: <Shield className="size-4" />,
                onSelect: () => {
                  void openModeration(row)
                },
              },
              {
                id: 'password',
                label: tx('Set admin password', 'تعيين كلمة مرور المدير'),
                icon: <KeyRound className="size-4" />,
                onSelect: () => {
                  setPwTarget(row)
                  setPwValue('')
                  setPwError(null)
                },
              },
              {
                id: 'delete',
                label: t('common.delete'),
                icon: <Trash2 className="size-4" />,
                destructive: true,
                onSelect: () => setDeleteTarget(row),
              },
            ]}
          />
        </div>
      ),
    },
  ], [t, tx, locale, deliveryMap, deliveryError])

  return (
    <EmailPageShell
      {...props}
      primaryAction={{
        label: tx('Create list', 'إنشاء قائمة'),
        icon: <Plus className="size-4" />,
        disabled: domains.length === 0,
        onClick: () => {
          setCreateError(null)
          setCreateOpen(true)
        },
      }}
      secondaryActions={[
        {
          id: 'apply',
          label: tx('Apply list routing', 'تطبيق توجيه القوائم'),
          disabled: !compositeRevision,
          onSelect: () => {
            void handleApplyDelivery()
          },
        },
        {
          id: 'refresh',
          label: t('common.refresh'),
          icon: <RefreshCw className="size-4" />,
          onSelect: () => {
            void loadLists()
          },
        },
      ]}
    >
      {loading ? (
        <TableSkeleton rows={5} columns={5} />
      ) : error ? (
        <ErrorState
          message={error.message}
          unknownOutcome={error.unknownOutcome}
          onRetry={loadLists}
        />
      ) : (
        <>
          {deliveryError && (
            <ErrorState
              tone="warn"
              title={t('states.partialDataTitle')}
              message={deliveryError.message}
              unknownOutcome={deliveryError.unknownOutcome}
              onRetry={loadLists}
            />
          )}
          <DataTable
            rows={lists}
            columns={columns}
            getRowId={r => r.id}
            getRowLabel={r => r.address}
            searchable
            searchPlaceholder={tx('Search mailing lists...', 'ابحث عن القوائم البريدية...')}
            searchMatcher={(r, q) => r.address.toLowerCase().includes(q) || r.name.toLowerCase().includes(q)}
            emptyTitle={tx('No mailing lists yet', 'لا توجد قوائم بريدية بعد')}
            emptyDescription={tx(
              'Create a mailing list to distribute messages to a group of subscribers.',
              'أنشئ قائمة بريدية لتوزيع الرسائل على مجموعة من المشتركين.',
            )}
            emptyAction={
              <Button
                variant="primary"
                size="sm"
                leadingIcon={<Plus className="size-4" />}
                disabled={domains.length === 0}
                onClick={() => setCreateOpen(true)}
              >
                {tx('Create list', 'إنشاء قائمة')}
              </Button>
            }
          />
        </>
      )}

      {/* Create List Drawer */}
      <Drawer
        open={createOpen}
        onOpenChange={setCreateOpen}
        title={tx('Create mailing list', 'إنشاء قائمة بريدية')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setCreateOpen(false)} disabled={createPending}>
              {t('common.cancel')}
            </Button>
            <Button type="submit" form="create-list-form" variant="primary" loading={createPending}>
              {tx('Create list', 'إنشاء القائمة')}
            </Button>
          </>
        }
      >
        <form id="create-list-form" className="ds-form" onSubmit={e => { void handleCreateList(e) }}>
          <Field label={tx('List name', 'اسم القائمة')} required>
            {({ id }) => (
              <Input
                id={id}
                technicalLtr
                value={createName}
                onChange={e => setCreateName(e.target.value)}
                placeholder="announcements"
                required
              />
            )}
          </Field>

          <Field label={tx('Domain', 'النطاق')} required>
            {({ id }) => (
              <Select
                id={id}
                value={createDomain}
                onValueChange={setCreateDomain}
                options={domains.map(d => ({ value: d.name, label: d.name }))}
              />
            )}
          </Field>

          <Field label={tx('Posting policy', 'سياسة النشر')}>
            {({ id }) => (
              <Select
                id={id}
                value={createModeration}
                onValueChange={v => setCreateModeration(v as 'members' | 'open' | 'moderated')}
                options={[
                  { value: 'members', label: tx('Members only', 'الأعضاء فقط') },
                  { value: 'open', label: tx('Open to anyone', 'مفتوحة للجميع') },
                  { value: 'moderated', label: tx('Moderated approval', 'بموافقة المشرف') },
                ]}
              />
            )}
          </Field>

          <Field label={tx('Self-subscription', 'الاشتراك الذاتي')}>
            {({ id }) => (
              <Select
                id={id}
                value={createSelfSub}
                onValueChange={v => setCreateSelfSub(v === 'open' ? 'open' : 'closed')}
                options={[
                  { value: 'closed', label: tx('Closed (admin managed)', 'مغلق (بإدارة المدير)') },
                  { value: 'open', label: tx('Open (members can subscribe)', 'مفتوح') },
                ]}
              />
            )}
          </Field>

          <Switch
            checked={createArchive}
            onCheckedChange={setCreateArchive}
            label={tx('Archive list messages', 'أرشفة رسائل القائمة')}
          />

          <Field
            label={tx('Initial subscribers', 'المشتركون الأوليون')}
            hint={tx('One email address per line.', 'عنوان بريد إلكتروني واحد في كل سطر.')}
          >
            {({ id }) => (
              <textarea
                id={id}
                rows={4}
                dir="ltr"
                className="ds-input font-mono"
                value={createMembers}
                onChange={e => setCreateMembers(e.target.value)}
                placeholder="member@example.com"
              />
            )}
          </Field>
          {createError && <ErrorState message={createError} />}
        </form>
      </Drawer>

      {/* Subscribers & Moderation Drawer */}
      <Drawer
        open={Boolean(modList)}
        onOpenChange={(open) => {
          if (!open) setModList(null)
        }}
        title={tx('Subscribers & moderation', 'المشتركون والإشراف')}
        description={modList?.address}
        footer={
          modData ? (
            <>
              <Button variant="secondary" onClick={() => setModList(null)} disabled={modSavePending}>
                {t('common.close')}
              </Button>
              <Button type="submit" form="list-moderation-form" variant="primary" loading={modSavePending}>
                {t('common.save')}
              </Button>
            </>
          ) : undefined
        }
      >
        {modLoading ? (
          <TableSkeleton rows={4} columns={2} />
        ) : modError ? (
          <ErrorState message={modError} onRetry={() => { if (modList) return openModeration(modList) }} />
        ) : modData ? (
          <div className="space-y-6">
            <div className="space-y-2">
              <h3 className="text-[16px] leading-[24px] font-semibold text-text">
                {tx('Subscribers', 'المشتركون')} ({formatNumber(modData.members.length, locale)})
              </h3>
              {modData.members.length === 0 ? (
                <p className="text-[13px] text-muted">{tx('No subscribers in this list.', 'لا يوجد مشتركون في هذه القائمة.')}</p>
              ) : (
                <div className="max-h-40 overflow-y-auto rounded-control border border-line bg-subtle p-2 space-y-1">
                  {modData.members.map(member => (
                    <div key={member} className="text-[13px] px-2 py-1 rounded-control bg-surface border border-line">
                      <LtrCode>{member}</LtrCode>
                    </div>
                  ))}
                </div>
              )}
            </div>

            <form id="list-moderation-form" className="ds-form pt-4 border-t border-line" onSubmit={e => { void handleSaveModeration(e) }}>
              <Field label={tx('Posting policy', 'سياسة النشر')}>
                {({ id }) => (
                  <Select
                    id={id}
                    value={modPostMode}
                    onValueChange={v => setModPostMode(v as 'open' | 'members' | 'moderated')}
                    options={[
                      { value: 'members', label: tx('Members only', 'الأعضاء فقط') },
                      { value: 'open', label: tx('Open to anyone', 'مفتوحة للجميع') },
                      { value: 'moderated', label: tx('Moderated approval', 'بموافقة المشرف') },
                    ]}
                  />
                )}
              </Field>

              <Field label={tx('Self-subscription', 'الاشتراك الذاتي')}>
                {({ id }) => (
                  <Select
                    id={id}
                    value={modSelfSub}
                    onValueChange={v => setModSelfSub(v === 'open' ? 'open' : 'closed')}
                    options={[
                      { value: 'closed', label: tx('Closed', 'مغلق') },
                      { value: 'open', label: tx('Open', 'مفتوح') },
                    ]}
                  />
                )}
              </Field>

              <Field label={tx('Moderator addresses (one per line)', 'عناوين المشرفين (سطر لكل عنوان)')}>
                {({ id }) => (
                  <textarea
                    id={id}
                    rows={3}
                    dir="ltr"
                    className="ds-input font-mono"
                    value={modModerators}
                    onChange={e => setModModerators(e.target.value)}
                  />
                )}
              </Field>

              <Field label={tx('Moderated members (one per line)', 'الأعضاء الخاضعون للإشراف')}>
                {({ id }) => (
                  <textarea
                    id={id}
                    rows={2}
                    dir="ltr"
                    className="ds-input font-mono"
                    value={modModeratedMembers}
                    onChange={e => setModModeratedMembers(e.target.value)}
                  />
                )}
              </Field>

              <Field label={tx('Max message size (bytes)', 'الحد الأقصى لحجم الرسالة (بايت)')}>
                {({ id }) => (
                  <Input
                    id={id}
                    type="number"
                    min={1024}
                    technicalLtr
                    value={modMaxBytes}
                    onChange={e => setModMaxBytes(e.target.value)}
                  />
                )}
              </Field>

              <Switch
                checked={modBlockAuto}
                onCheckedChange={setModBlockAuto}
                label={tx('Block automated/bulk headers', 'حظر الرسائل الآلية')}
              />
            </form>

            <div className="pt-4 border-t border-line space-y-3">
              <div className="flex items-center justify-between gap-2">
                <h3 className="text-[16px] leading-[24px] font-semibold text-text">
                  {tx('Held moderation queue', 'قائمة الرسائل المعلّقة للإشراف')}
                </h3>
                <Button variant="secondary" size="sm" loading={queueLoading} onClick={() => { void loadHeldQueue() }}>
                  {tx('Load queue', 'جلب القائمة')}
                </Button>
              </div>
              {queueRows !== null && (
                queueRows.length === 0 ? (
                  <EmptyState title={tx('Queue is empty', 'قائمة الانتظار فارغة')} />
                ) : (
                  <div className="space-y-2">
                    {queueRows.map(msg => (
                      <div key={msg.id} className="rounded-control border border-line bg-subtle p-3 space-y-2">
                        <div className="flex items-start justify-between gap-2">
                          <div className="min-w-0">
                            <p className="font-medium text-text truncate">{msg.subject || tx('(No subject)', '(بدون موضوع)')}</p>
                            <p className="text-[12px] text-muted">
                              <LtrCode>{msg.from}</LtrCode> · <LtrCode>{formatBytes(msg.size, locale)}</LtrCode> · <LtrCode>{formatDateTime(msg.at, locale)}</LtrCode>
                            </p>
                          </div>
                          <StatusBadge tone="warn" label={msg.reason} />
                        </div>
                        <div className="flex flex-wrap gap-2">
                          <Button
                            variant="primary"
                            size="sm"
                            leadingIcon={<Check className="size-3.5" />}
                            onClick={() => { void handleQueueDecision(msg.id, 'approve') }}
                          >
                            {tx('Approve', 'موافقة')}
                          </Button>
                          <Button
                            variant="danger"
                            size="sm"
                            leadingIcon={<XCircle className="size-3.5" />}
                            onClick={() => { void handleQueueDecision(msg.id, 'discard') }}
                          >
                            {tx('Discard', 'تجاهل')}
                          </Button>
                        </div>
                      </div>
                    ))}
                  </div>
                )
              )}
            </div>
          </div>
        ) : null}
      </Drawer>

      {/* Set List Admin Password Drawer */}
      <Drawer
        open={Boolean(pwTarget)}
        onOpenChange={(open) => {
          if (!open) setPwTarget(null)
        }}
        title={tx('Set list administrator password', 'تعيين كلمة مرور مدير القائمة')}
        description={pwTarget?.address}
        footer={
          <>
            <Button variant="secondary" onClick={() => setPwTarget(null)} disabled={pwPending}>
              {t('common.cancel')}
            </Button>
            <Button type="submit" form="list-pw-form" variant="primary" loading={pwPending}>
              {t('common.save')}
            </Button>
          </>
        }
      >
        <form id="list-pw-form" className="ds-form" onSubmit={e => { void handleSavePassword(e) }}>
          <Field label={tx('New administrator password', 'كلمة مرور المدير الجديدة')} required>
            {({ id }) => (
              <Input
                id={id}
                type="password"
                technicalLtr
                minLength={8}
                value={pwValue}
                onChange={e => setPwValue(e.target.value)}
                autoComplete="new-password"
                required
                onGenerate={setPwValue}
              />
            )}
          </Field>
          {pwError && <ErrorState message={pwError} />}
        </form>
      </Drawer>

      {/* Delete List Confirmation */}
      <ConfirmDialog
        open={Boolean(deleteTarget)}
        onOpenChange={(open) => {
          if (!open) setDeleteTarget(null)
        }}
        title={tx('Delete mailing list', 'حذف القائمة البريدية')}
        description={tx('The list, its subscribers and its moderation settings are deleted, and its address stops working. This cannot be undone.', 'تُحذف القائمة ومشتركوها وإعدادات الإشراف، ويتوقف عنوانها عن العمل. لا يمكن التراجع.')}
        targetLabel={deleteTarget?.address}
        destructive
        confirmLabel={t('common.delete')}
        onConfirm={async () => {
          if (!deleteTarget) return
          await apiDelete(`/api/mail/mailing-lists/${encodeURIComponent(deleteTarget.id)}`)
          pushToast({ title: tx('Mailing list deleted', 'تم حذف القائمة البريدية'), description: deleteTarget.address, tone: 'ok' })
          await loadLists()
        }}
      />
    </EmailPageShell>
  )
}
