import { KeyRound, Mail, PauseCircle, Pencil, PlayCircle, Plus, RefreshCw, Trash2 } from 'lucide-react'
import { useCallback, useEffect, useMemo, useState } from 'react'
import {
  ActionMenu,
  Bdi,
  Button,
  ConfirmDialog,
  DataTable,
  Dialog,
  Drawer,
  ErrorState,
  Field,
  Input,
  LiveReadState,
  PageHeader,
  StatusBadge,
  Switch,
  TableSkeleton,
  useToast,
  type DataTableColumn,
} from '../../../components/index.ts'
import { apiDelete, apiGet, apiPatch, apiPost } from '../../../lib/api-client.ts'
import { formatBytes, formatNumber } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import {
  ALL_RESELLER_ACLS,
  bi,
  buildBreadcrumbs,
  extractErrorMessage,
  formatLimitValue,
  formatMibLimit,
  generateStrongPassword,
  type AccountRecord,
  type LimitValue,
  type ResellerAclKey,
  type ResellerRecord,
  type ResellerUsageEntry,
  type WorkspacePageProps,
} from './shared.tsx'

interface ResellersUsageResponse {
  readonly resellers: Readonly<Record<string, ResellerUsageEntry>>
}

export default function ResellersPage({ surface, section, page }: WorkspacePageProps) {
  const { locale, t, tPage, tSection } = useI18n()
  const { pushToast } = useToast()

  const [loading, setLoading] = useState(true)
  const [error, setError] = useState<{ message: string; unknownOutcome: boolean } | null>(null)
  const [resellers, setResellers] = useState<readonly ResellerRecord[]>([])
  const [usageById, setUsageById] = useState<Readonly<Record<string, ResellerUsageEntry>>>({})
  const [accounts, setAccounts] = useState<readonly AccountRecord[]>([])

  const [createOpen, setCreateOpen] = useState(false)
  const [newUsername, setNewUsername] = useState('')
  const [newPassword, setNewPassword] = useState('')
  const [newEmail, setNewEmail] = useState('')
  const [newMaxAccounts, setNewMaxAccounts] = useState('10')
  const [newTotalDiskMb, setNewTotalDiskMb] = useState('10240')
  const [newTotalBandwidthMb, setNewTotalBandwidthMb] = useState('102400')
  const [newOversellDisk, setNewOversellDisk] = useState(false)
  const [newOversellBw, setNewOversellBw] = useState(false)
  const [newAcl, setNewAcl] = useState<readonly ResellerAclKey[]>(['list-accounts', 'create-account', 'edit-account'])
  const [creating, setCreating] = useState(false)

  const [editing, setEditing] = useState<ResellerRecord | null>(null)
  const [editEmail, setEditEmail] = useState('')
  const [editMaxAccounts, setEditMaxAccounts] = useState('')
  const [editTotalDiskMb, setEditTotalDiskMb] = useState('')
  const [editTotalBwMb, setEditTotalBwMb] = useState('')
  const [editOversellDisk, setEditOversellDisk] = useState(false)
  const [editOversellBw, setEditOversellBw] = useState(false)
  const [savingEdit, setSavingEdit] = useState(false)

  const [suspendTarget, setSuspendTarget] = useState<ResellerRecord | null>(null)
  const [suspendReason, setSuspendReason] = useState('')
  const [suspending, setSuspending] = useState(false)
  const [unsuspendTarget, setUnsuspendTarget] = useState<ResellerRecord | null>(null)
  const [deleteTarget, setDeleteTarget] = useState<ResellerRecord | null>(null)

  const [emailOpen, setEmailOpen] = useState(false)
  const [emailSubject, setEmailSubject] = useState('')
  const [emailBody, setEmailBody] = useState('')
  const [sendingEmail, setSendingEmail] = useState(false)

  const load = useCallback(async () => {
    setLoading(true)
    setError(null)
    try {
      const [resList, usageRes, accRes] = await Promise.all([
        apiGet<{ resellers: readonly ResellerRecord[] }>('/api/resellers'),
        apiGet<ResellersUsageResponse>('/api/resellers/usage').catch(() => ({ resellers: {} as Record<string, ResellerUsageEntry> })),
        apiGet<{ accounts: readonly AccountRecord[] }>('/api/accounts').catch(() => ({ accounts: [] as AccountRecord[] })),
      ])
      setResellers(resList.resellers ?? [])
      setUsageById(usageRes.resellers ?? {})
      setAccounts(accRes.accounts ?? [])
    } catch (err) {
      setError(extractErrorMessage(err, locale))
    } finally {
      setLoading(false)
    }
  }, [locale])

  useEffect(() => {
    void load()
  }, [load])

  const ownedCountById = useMemo(() => {
    const map = new Map<string, number>()
    for (const acc of accounts) {
      if (acc.ownerId) map.set(acc.ownerId, (map.get(acc.ownerId) ?? 0) + 1)
    }
    return map
  }, [accounts])

  const parseLimit = (raw: string): LimitValue | null => {
    const tVal = raw.trim().toLowerCase()
    if (tVal === 'unlimited') return 'unlimited'
    if (/^\d{1,10}$/.test(tVal)) return Number(tVal)
    return null
  }

  const openEditDrawer = useCallback((r: ResellerRecord) => {
    setEditing(r)
    setEditEmail(r.contactEmail ?? '')
    setEditMaxAccounts(String(r.maxAccounts))
    setEditTotalDiskMb(String(r.totalDiskMb))
    setEditTotalBwMb(String(r.totalBandwidthMb))
    setEditOversellDisk(r.oversell.disk)
    setEditOversellBw(r.oversell.bandwidth)
  }, [])

  const handleCreate = async () => {
    if (creating) return
    const maxAccounts = parseLimit(newMaxAccounts)
    const totalDiskMb = parseLimit(newTotalDiskMb)
    const totalBandwidthMb = parseLimit(newTotalBandwidthMb)
    if (maxAccounts === null || totalDiskMb === null || totalBandwidthMb === null) {
      pushToast({ title: bi(locale, 'Invalid capacity limit', 'حد السعة غير صالح'), tone: 'bad' })
      return
    }
    setCreating(true)
    try {
      await apiPost('/api/resellers', {
        username: newUsername.trim().toLowerCase(),
        password: newPassword,
        acl: newAcl,
        maxAccounts,
        totalDiskMb,
        totalBandwidthMb,
        oversell: { disk: newOversellDisk, bandwidth: newOversellBw },
        nameservers: [],
        delegatedIps: [],
        ...(newEmail.trim() ? { contactEmail: newEmail.trim() } : {}),
      })
      setCreateOpen(false)
      setNewUsername('')
      setNewPassword('')
      setNewEmail('')
      pushToast({ title: bi(locale, 'Reseller created', 'تم إنشاء الموزع'), tone: 'ok' })
      await load()
    } catch (err) {
      const info = extractErrorMessage(err, locale)
      pushToast({ title: bi(locale, 'Create failed', 'تعذر إنشاء الموزع'), description: info.message, tone: 'bad' })
    } finally {
      setCreating(false)
    }
  }

  const handleSaveEdit = async () => {
    if (!editing || savingEdit) return
    const maxAccounts = parseLimit(editMaxAccounts)
    const totalDiskMb = parseLimit(editTotalDiskMb)
    const totalBandwidthMb = parseLimit(editTotalBwMb)
    if (maxAccounts === null || totalDiskMb === null || totalBandwidthMb === null) {
      pushToast({ title: bi(locale, 'Invalid capacity limit', 'حد السعة غير صالح'), tone: 'bad' })
      return
    }
    setSavingEdit(true)
    try {
      await apiPatch(`/api/resellers/${editing.id}`, {
        contactEmail: editEmail.trim() || undefined,
        maxAccounts,
        totalDiskMb,
        totalBandwidthMb,
        oversell: { disk: editOversellDisk, bandwidth: editOversellBw },
      })
      setEditing(null)
      pushToast({ title: bi(locale, 'Reseller updated', 'تم تحديث الموزع'), tone: 'ok' })
      await load()
    } catch (err) {
      const info = extractErrorMessage(err, locale)
      pushToast({ title: bi(locale, 'Update failed', 'تعذر التحديث'), description: info.message, tone: 'bad' })
    } finally {
      setSavingEdit(false)
    }
  }

  const handleSendEmail = async () => {
    if (sendingEmail) return
    setSendingEmail(true)
    try {
      const res = await apiPost<{ sent: string[]; failed: unknown[] }>('/api/resellers/email', {
        subject: emailSubject.trim(),
        body: emailBody,
      })
      setEmailOpen(false)
      setEmailSubject('')
      setEmailBody('')
      pushToast({
        title: bi(locale, 'Message sent to resellers', 'تم إرسال الرسالة للموزعين'),
        description: bi(locale, `Sent: ${formatNumber(res.sent.length, locale)}`, `تم الإرسال: ${formatNumber(res.sent.length, locale)}`),
        tone: res.failed.length > 0 ? 'warn' : 'ok',
      })
    } catch (err) {
      const info = extractErrorMessage(err, locale)
      pushToast({ title: bi(locale, 'Email failed', 'تعذر الإرسال'), description: info.message, tone: 'bad' })
    } finally {
      setSendingEmail(false)
    }
  }

  const columns = useMemo<DataTableColumn<ResellerRecord>[]>(() => [
    {
      id: 'username',
      header: bi(locale, 'Reseller', 'الموزع'),
      sortValue: r => r.username,
      mobileRole: 'primary',
      cell: r => (
        <div className="min-w-0">
          <button
            type="button"
            onClick={() => openEditDrawer(r)}
            className="font-mono font-semibold text-accent hover:underline cursor-pointer text-start min-h-[44px] sm:min-h-0 inline-flex items-center"
          >
            <Bdi>{r.username}</Bdi>
          </button>
          <div className="text-[12px] leading-[18px] text-muted truncate">
            {r.contactEmail ? <Bdi>{r.contactEmail}</Bdi> : bi(locale, 'No contact email', 'لا يوجد بريد تواصل')}
          </div>
        </div>
      ),
    },
    {
      id: 'accounts',
      header: bi(locale, 'Accounts', 'الحسابات'),
      sortValue: r => ownedCountById.get(r.id) ?? 0,
      numeric: true,
      mobileRole: 'metric',
      cell: r => {
        const count = usageById[r.id]?.accounts ?? ownedCountById.get(r.id) ?? 0
        return (
          <span className="tabular-nums">
            <Bdi>{formatNumber(count, locale)}</Bdi> / <Bdi>{formatLimitValue(r.maxAccounts, locale)}</Bdi>
          </span>
        )
      },
    },
    {
      id: 'disk',
      header: bi(locale, 'Disk usage / cap', 'استخدام / حد القرص'),
      mobileRole: 'secondary',
      cell: r => {
        const disk = usageById[r.id]?.disk
        const usedText = disk?.state === 'read' && disk.bytes !== null ? formatBytes(disk.bytes, locale) : '—'
        return (
          <span className="tabular-nums text-[13px]">
            <Bdi>{usedText}</Bdi> / <Bdi>{formatMibLimit(r.totalDiskMb, locale)}</Bdi>
          </span>
        )
      },
    },
    {
      id: 'traffic',
      header: bi(locale, 'Traffic / cap', 'حركة المرور / الحد'),
      cell: r => {
        const traffic = usageById[r.id]?.traffic
        const usedText = traffic?.state === 'read' && traffic.bytes !== null ? formatBytes(traffic.bytes, locale) : '—'
        return (
          <span className="tabular-nums text-[13px]">
            <Bdi>{usedText}</Bdi> / <Bdi>{formatMibLimit(r.totalBandwidthMb, locale)}</Bdi>
          </span>
        )
      },
    },
    {
      id: 'status',
      header: t('common.status'),
      cell: r => (
        <div className="flex flex-wrap items-center gap-1.5">
          <StatusBadge
            tone={r.suspended ? 'warn' : 'ok'}
            label={r.suspended ? bi(locale, 'Suspended', 'معلّق') : t('common.active')}
          />
          {(r.oversell.disk || r.oversell.bandwidth) && (
            <StatusBadge tone="info" label={bi(locale, 'Oversell', 'تجاوز التخصيص')} />
          )}
        </div>
      ),
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: r => (
        <ActionMenu
          items={[
            {
              id: 'edit',
              label: t('common.edit'),
              icon: <Pencil className="size-4" />,
              onSelect: () => openEditDrawer(r),
            },
            r.suspended
              ? {
                  id: 'unsuspend',
                  label: bi(locale, 'Unsuspend', 'إلغاء التعليق'),
                  icon: <PlayCircle className="size-4" />,
                  onSelect: () => setUnsuspendTarget(r),
                }
              : {
                  id: 'suspend',
                  label: bi(locale, 'Suspend', 'تعليق'),
                  icon: <PauseCircle className="size-4" />,
                  onSelect: () => {
                    setSuspendReason('')
                    setSuspendTarget(r)
                  },
                },
            {
              id: 'delete',
              label: t('common.delete'),
              icon: <Trash2 className="size-4" />,
              destructive: true,
              onSelect: () => setDeleteTarget(r),
            },
          ]}
        />
      ),
    },
  ], [locale, t, ownedCountById, usageById, openEditDrawer])

  const pageTitle = tPage(surface, page.id, page.name)
  const sectionTitle = tSection(surface, section.id, section.name)

  return (
    <div className="space-y-4">
      <PageHeader
        title={pageTitle}
        breadcrumbs={buildBreadcrumbs(surface, sectionTitle, pageTitle, page.route)}
        statusPill={<LiveReadState state={page.disposition ?? 'verified'} />}
        primaryAction={{
          label: bi(locale, 'Add reseller', 'إضافة موزع'),
          icon: <Plus className="size-4" />,
          onClick: () => setCreateOpen(true),
        }}
        secondaryActions={[
          {
            id: 'email-resellers',
            label: bi(locale, 'Email all resellers', 'مراسلة جميع الموزعين'),
            icon: <Mail className="size-4" />,
            onSelect: () => setEmailOpen(true),
          },
        ]}
      />

      {error && <ErrorState message={error.message} unknownOutcome={error.unknownOutcome} onRetry={() => void load()} />}

      {loading ? (
        <TableSkeleton rows={5} columns={5} />
      ) : (
        <DataTable
          rows={resellers}
          columns={columns}
          getRowId={r => r.id}
          getRowLabel={r => r.username}
          searchable
          searchPlaceholder={bi(locale, 'Search resellers...', 'ابحث عن الموزعين...')}
          searchMatcher={(r, q) =>
            r.username.toLowerCase().includes(q) || (r.contactEmail?.toLowerCase().includes(q) ?? false)}
          toolbarExtra={
            <Button variant="secondary" size="sm" leadingIcon={<RefreshCw className="size-4" />} onClick={() => void load()}>
              {t('common.refresh')}
            </Button>
          }
          emptyTitle={bi(locale, 'No resellers yet', 'لا يوجد موزعون بعد')}
          emptyDescription={bi(locale, 'Add a reseller to delegate account creation and package quotas.', 'أضف موزعًا لتفويض إنشاء الحسابات وحصص الخطط.')}
          emptyAction={
            <Button variant="primary" size="sm" onClick={() => setCreateOpen(true)}>
              {bi(locale, 'Add reseller', 'إضافة موزع')}
            </Button>
          }
        />
      )}

      <Dialog
        open={createOpen}
        onOpenChange={(open) => { if (!open && !creating) setCreateOpen(false) }}
        title={bi(locale, 'Add reseller', 'إضافة موزع')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setCreateOpen(false)} disabled={creating}>
              {t('common.cancel')}
            </Button>
            <Button variant="primary" loading={creating} onClick={() => void handleCreate()}>
              {t('common.create')}
            </Button>
          </>
        }
      >
        <div className="ds-form">
          <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
            <Field label={t('auth.usernameLabel')} required>
              {({ id }) => <Input id={id} technicalLtr maxLength={16} value={newUsername} onChange={e => setNewUsername(e.target.value)} />}
            </Field>
            <Field label={bi(locale, 'Contact email', 'البريد الإلكتروني للتواصل')}>
              {({ id }) => <Input id={id} type="email" technicalLtr value={newEmail} onChange={e => setNewEmail(e.target.value)} />}
            </Field>
          </div>
          <Field label={t('auth.passwordLabel')} required>
            {({ id }) => (
              <div className="flex flex-wrap items-center gap-2">
                <div className="flex-1 min-w-[180px]">
                  <Input id={id} type="password" allowPasswordToggle autoComplete="new-password" value={newPassword} onChange={e => setNewPassword(e.target.value)} />
                </div>
                <Button variant="secondary" size="sm" leadingIcon={<KeyRound className="size-4" />} onClick={() => setNewPassword(generateStrongPassword())}>
                  {bi(locale, 'Generate', 'توليد')}
                </Button>
              </div>
            )}
          </Field>
          <div className="grid grid-cols-1 sm:grid-cols-3 gap-4">
            <Field label={bi(locale, 'Max accounts', 'أقصى حسابات')}>
              {({ id }) => <Input id={id} technicalLtr value={newMaxAccounts} onChange={e => setNewMaxAccounts(e.target.value)} />}
            </Field>
            <Field label={bi(locale, 'Total disk (MiB)', 'إجمالي القرص (MiB)')}>
              {({ id }) => <Input id={id} technicalLtr value={newTotalDiskMb} onChange={e => setNewTotalDiskMb(e.target.value)} />}
            </Field>
            <Field label={bi(locale, 'Total BW (MiB)', 'إجمالي النطاق (MiB)')}>
              {({ id }) => <Input id={id} technicalLtr value={newTotalBandwidthMb} onChange={e => setNewTotalBandwidthMb(e.target.value)} />}
            </Field>
          </div>
          <Switch checked={newOversellDisk} onCheckedChange={setNewOversellDisk} label={bi(locale, 'Allow disk overselling', 'السماح بتجاوز تخصيص القرص')} />
          <Switch checked={newOversellBw} onCheckedChange={setNewOversellBw} label={bi(locale, 'Allow bandwidth overselling', 'السماح بتجاوز تخصيص النطاق الترددي')} />
          <fieldset className="border border-line rounded-control p-3 space-y-2">
            <legend className="px-1 text-[13px] font-semibold text-text">{bi(locale, 'Initial privileges', 'الصلاحيات الأولية')}</legend>
            <div className="grid grid-cols-1 sm:grid-cols-2 gap-1.5">
              {ALL_RESELLER_ACLS.map(item => (
                <label key={item.key} className="inline-flex items-center gap-2 min-h-[44px] sm:min-h-[28px] text-[13px] cursor-pointer">
                  <input
                    type="checkbox"
                    checked={newAcl.includes(item.key)}
                    onChange={(e) => {
                      setNewAcl(prev => e.target.checked ? [...prev, item.key] : prev.filter(k => k !== item.key))
                    }}
                    className="size-4 accent-accent cursor-pointer"
                  />
                  <span>{bi(locale, item.en, item.ar)}</span>
                </label>
              ))}
            </div>
          </fieldset>
        </div>
      </Dialog>

      <Drawer
        open={editing !== null}
        onOpenChange={(open) => { if (!open) setEditing(null) }}
        title={editing ? editing.username : ''}
        footer={
          <>
            <Button variant="secondary" onClick={() => setEditing(null)} disabled={savingEdit}>
              {t('common.cancel')}
            </Button>
            <Button variant="primary" loading={savingEdit} onClick={() => void handleSaveEdit()}>
              {t('common.save')}
            </Button>
          </>
        }
      >
        {editing && (
          <div className="ds-form">
            <Field label={bi(locale, 'Contact email', 'البريد الإلكتروني للتواصل')}>
              {({ id }) => <Input id={id} type="email" technicalLtr value={editEmail} onChange={e => setEditEmail(e.target.value)} />}
            </Field>
            <Field label={bi(locale, 'Max accounts (number or "unlimited")', 'الحد الأقصى للحسابات (رقم أو "unlimited")')}>
              {({ id }) => <Input id={id} technicalLtr value={editMaxAccounts} onChange={e => setEditMaxAccounts(e.target.value)} />}
            </Field>
            <Field label={bi(locale, 'Total disk (MiB or "unlimited")', 'إجمالي القرص (MiB أو "unlimited")')}>
              {({ id }) => <Input id={id} technicalLtr value={editTotalDiskMb} onChange={e => setEditTotalDiskMb(e.target.value)} />}
            </Field>
            <Field label={bi(locale, 'Total bandwidth (MiB/mo or "unlimited")', 'إجمالي النطاق الترددي (MiB/شهر أو "unlimited")')}>
              {({ id }) => <Input id={id} technicalLtr value={editTotalBwMb} onChange={e => setEditTotalBwMb(e.target.value)} />}
            </Field>
            <Switch checked={editOversellDisk} onCheckedChange={setEditOversellDisk} label={bi(locale, 'Allow disk overselling', 'السماح بتجاوز تخصيص القرص')} />
            <Switch checked={editOversellBw} onCheckedChange={setEditOversellBw} label={bi(locale, 'Allow bandwidth overselling', 'السماح بتجاوز تخصيص النطاق الترددي')} />
          </div>
        )}
      </Drawer>

      <Dialog
        open={suspendTarget !== null}
        onOpenChange={(open) => { if (!open && !suspending) setSuspendTarget(null) }}
        title={bi(locale, 'Suspend reseller', 'تعليق الموزع')}
        description={suspendTarget?.username}
        footer={
          <>
            <Button variant="secondary" onClick={() => setSuspendTarget(null)} disabled={suspending}>
              {t('common.cancel')}
            </Button>
            <Button
              variant="primary"
              loading={suspending}
              onClick={async () => {
                if (!suspendTarget || suspending) return
                setSuspending(true)
                try {
                  await apiPost(`/api/resellers/${suspendTarget.id}/suspend`, suspendReason.trim() ? { reason: suspendReason.trim() } : {})
                  setSuspendTarget(null)
                  pushToast({ title: bi(locale, 'Reseller suspended', 'تم تعليق الموزع'), tone: 'ok' })
                  await load()
                } catch (err) {
                  const info = extractErrorMessage(err, locale)
                  pushToast({ title: bi(locale, 'Suspend failed', 'تعذر التعليق'), description: info.message, tone: 'bad' })
                } finally {
                  setSuspending(false)
                }
              }}
            >
              {bi(locale, 'Suspend', 'تعليق')}
            </Button>
          </>
        }
      >
        <Field label={bi(locale, 'Reason (optional)', 'السبب (اختياري)')}>
          {({ id }) => <Input id={id} value={suspendReason} onChange={e => setSuspendReason(e.target.value)} />}
        </Field>
      </Dialog>

      <ConfirmDialog
        open={unsuspendTarget !== null}
        onOpenChange={(open) => { if (!open) setUnsuspendTarget(null) }}
        title={bi(locale, 'Unsuspend reseller', 'إلغاء تعليق الموزع')}
        description={bi(locale, 'Restores sign-in for the reseller and accounts suspended by this reseller hold.', 'يعيد تسجيل الدخول للموزع والحسابات المعلقة بسبب تعليق الموزع.')}
        targetLabel={unsuspendTarget?.username}
        confirmLabel={bi(locale, 'Unsuspend', 'إلغاء التعليق')}
        onConfirm={async () => {
          if (!unsuspendTarget) return
          await apiPost(`/api/resellers/${unsuspendTarget.id}/unsuspend`, {})
          pushToast({ title: bi(locale, 'Reseller unsuspended', 'تم إلغاء تعليق الموزع'), tone: 'ok' })
          await load()
        }}
      />

      <ConfirmDialog
        open={deleteTarget !== null}
        onOpenChange={(open) => { if (!open) setDeleteTarget(null) }}
        title={bi(locale, 'Delete reseller', 'حذف الموزع')}
        description={bi(locale, 'Reassign owned accounts before removing a reseller. Type the username to confirm.', 'انقل ملكية الحسابات المملوكة قبل حذف الموزع. اكتب اسم المستخدم للتأكيد.')}
        targetLabel={deleteTarget?.username}
        requireTypedTarget
        destructive
        confirmLabel={t('common.delete')}
        onConfirm={async () => {
          if (!deleteTarget) return
          await apiDelete(`/api/resellers/${deleteTarget.id}`)
          pushToast({ title: bi(locale, 'Reseller deleted', 'تم حذف الموزع'), tone: 'ok' })
          await load()
        }}
      />

      <Dialog
        open={emailOpen}
        onOpenChange={(open) => { if (!open && !sendingEmail) setEmailOpen(false) }}
        title={bi(locale, 'Email all resellers', 'مراسلة جميع الموزعين')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setEmailOpen(false)} disabled={sendingEmail}>
              {t('common.cancel')}
            </Button>
            <Button variant="primary" loading={sendingEmail} onClick={() => void handleSendEmail()}>
              {bi(locale, 'Send', 'إرسال')}
            </Button>
          </>
        }
      >
        <div className="ds-form">
          <Field label={bi(locale, 'Subject', 'الموضوع')} required>
            {({ id }) => <Input id={id} value={emailSubject} onChange={e => setEmailSubject(e.target.value)} maxLength={200} />}
          </Field>
          <Field label={bi(locale, 'Message', 'الرسالة')} required>
            {({ id }) => (
              <textarea
                id={id}
                rows={5}
                maxLength={20000}
                value={emailBody}
                onChange={e => setEmailBody(e.target.value)}
                className="ds-input"
              />
            )}
          </Field>
        </div>
      </Dialog>
    </div>
  )
}
