import { Mail, PauseCircle, Pencil, PlayCircle, Plus, RefreshCw, Trash2 } from 'lucide-react'
import { useCallback, useMemo, useState } from 'react'
import {
  ActionMenu,
  Bdi,
  Button,
  Combobox,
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
  StatusBadge,
  Switch,
  TableSkeleton,
  useForm,
  useToast,
  type DataTableColumn,
  type RowAction,
  type ToastInput,
} from '../../../components/index.ts'
import { apiDelete, apiGet, apiPatch, apiPost, readIfAllowed } from '../../../lib/api-client.ts'
import { formatBytes, formatNumber } from '../../../lib/formatters.ts'
import { isEmail, isUsername, parseLimit, PASSWORD_MIN } from '../../../lib/form-rules.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { nameList, partialResult } from '../../../lib/partial-result.ts'
import type { LocaleCode } from '../../../lib/types.ts'
import {
  buildBreadcrumbs,
  extractErrorMessage,
  formatLimitValue,
  formatMibLimit,
  type AccountRecord,
  type ResellerAclKey,
  type ResellerRecord,
  type ResellerUsageEntry,
  type WorkspacePageProps,
} from './shared.tsx'
import { ALL_RESELLER_ACLS } from './reseller-acls.ts'
import './messages.ts'

/** The accounts of the reseller the change reached, and those it could not. */
interface ResellerSuspensionReply {
  readonly changed: readonly string[]
  readonly failed: readonly string[]
}

interface ResellerEmailReply {
  readonly sent: readonly unknown[]
  readonly failed: readonly { readonly username: string }[]
  /** Resellers with no address to write to. */
  readonly withoutContact: readonly string[]
}

/** What became of a message to all resellers: a reseller without an address got nothing either. */
export function resellerEmailResult({ sent, failed, withoutContact }: ResellerEmailReply, locale: LocaleCode): ToastInput {
  const result = partialResult(locale, {
    title: translate(locale, 'xwhmAccounts.resellers.messageSentResellers'),
    description: translate(locale, 'xwhmAccounts.resellers.sentSentcount', { sentCount: formatNumber(sent.length, locale) }),
    failed: failed.map(({ username }) => username),
  })
  if (withoutContact.length === 0) return result
  const missed = `${translate(locale, 'xwhmAccounts.resellers.noContactEmail')}: ${nameList(withoutContact, locale)}`
  return { ...result, description: `${result.description}. ${missed}`, tone: 'warn' }
}

interface ResellersUsageResponse {
  readonly resellers: Readonly<Record<string, ResellerUsageEntry>>
}

export default function ResellersPage({ surface, section, page }: WorkspacePageProps) {
  const { locale, t, tPage, tSection } = useI18n()
  const { pushToast } = useToast()

  const { data, loading, error: loadError, reload: load } = useLiveResource(
    async (signal) => {
      const [resList, usageRes, accRes] = await Promise.all([
        apiGet<{ resellers: readonly ResellerRecord[] }>('/api/resellers', { signal }),
        readIfAllowed(apiGet<ResellersUsageResponse>('/api/resellers/usage', { signal }), { resellers: {} }),
        readIfAllowed(apiGet<{ accounts: readonly AccountRecord[] }>('/api/accounts', { signal }), { accounts: [] }),
      ])
      return { resellers: resList.resellers ?? [], usageById: usageRes.resellers ?? {}, accounts: accRes.accounts ?? [] }
    },
    { topics: ['state', 'job'] },
  )
  const resellers: readonly ResellerRecord[] = data?.resellers ?? []
  const usageById: Readonly<Record<string, ResellerUsageEntry>> = data?.usageById ?? {}
  const accounts: readonly AccountRecord[] = data?.accounts ?? []
  const error = useMemo(() => (loadError ? extractErrorMessage(loadError, locale) : null), [loadError, locale])

  const [createOpen, setCreateOpen] = useState(false)
  const [newLogin, setNewLogin] = useState<'account' | 'own'>('account')
  const [newAccountId, setNewAccountId] = useState('')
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
  const createForm = useForm()

  const [editing, setEditing] = useState<ResellerRecord | null>(null)
  const [editEmail, setEditEmail] = useState('')
  const [editMaxAccounts, setEditMaxAccounts] = useState('')
  const [editTotalDiskMb, setEditTotalDiskMb] = useState('')
  const [editTotalBwMb, setEditTotalBwMb] = useState('')
  const [editOversellDisk, setEditOversellDisk] = useState(false)
  const [editOversellBw, setEditOversellBw] = useState(false)
  const [savingEdit, setSavingEdit] = useState(false)
  const editForm = useForm()

  const [suspendTarget, setSuspendTarget] = useState<ResellerRecord | null>(null)
  const [suspendReason, setSuspendReason] = useState('')
  const [suspending, setSuspending] = useState(false)
  const [deleteTarget, setDeleteTarget] = useState<ResellerRecord | null>(null)

  const [emailOpen, setEmailOpen] = useState(false)
  const [emailSubject, setEmailSubject] = useState('')
  const [emailBody, setEmailBody] = useState('')
  const [sendingEmail, setSendingEmail] = useState(false)

  const ownedCountById = useMemo(() => {
    const map = new Map<string, number>()
    for (const acc of accounts) {
      if (acc.ownerId) map.set(acc.ownerId, (map.get(acc.ownerId) ?? 0) + 1)
    }
    return map
  }, [accounts])

  // An account another reseller owns cannot get access: its owner can set its password.
  const promotable = useMemo(() => {
    const taken = new Set(resellers.map(r => r.username))
    return accounts
      .filter(a => a.status === 'active' && !a.ownerId && !taken.has(a.username))
      .map(a => ({ value: a.id, label: a.username, description: a.primaryDomain }))
  }, [accounts, resellers])

  const limitProblem = (raw: string) => (parseLimit(raw) === null ? t('forms.limit') : null)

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
    if (maxAccounts === null || totalDiskMb === null || totalBandwidthMb === null) return
    setCreating(true)
    try {
      await apiPost('/api/resellers', {
        ...(newLogin === 'account'
          ? { accountId: newAccountId }
          : { username: newUsername.trim().toLowerCase(), password: newPassword }),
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
      setNewAccountId('')
      setNewUsername('')
      setNewPassword('')
      setNewEmail('')
      pushToast({ title: translate(locale, 'xwhmAccounts.resellers.resellerCreated'), tone: 'ok' })
      await load()
    } catch (err) {
      if (createForm.refuse(err)) return
      const info = extractErrorMessage(err, locale)
      pushToast({ title: translate(locale, 'xwhmAccounts.resellers.createFailed'), description: info.message, tone: 'bad' })
    } finally {
      setCreating(false)
    }
  }

  const handleSaveEdit = async () => {
    if (!editing || savingEdit) return
    const maxAccounts = parseLimit(editMaxAccounts)
    const totalDiskMb = parseLimit(editTotalDiskMb)
    const totalBandwidthMb = parseLimit(editTotalBwMb)
    if (maxAccounts === null || totalDiskMb === null || totalBandwidthMb === null) return
    setSavingEdit(true)
    try {
      await apiPatch(`/api/resellers/${editing.id}`, {
        contactEmail: editEmail.trim() || null,
        maxAccounts,
        totalDiskMb,
        totalBandwidthMb,
        oversell: { disk: editOversellDisk, bandwidth: editOversellBw },
      })
      setEditing(null)
      pushToast({ title: translate(locale, 'xwhmAccounts.resellers.resellerUpdated'), tone: 'ok' })
      await load()
    } catch (err) {
      if (editForm.refuse(err)) return
      const info = extractErrorMessage(err, locale)
      pushToast({ title: translate(locale, 'xwhmAccounts.common.updateFailed'), description: info.message, tone: 'bad' })
    } finally {
      setSavingEdit(false)
    }
  }

  const handleSendEmail = async () => {
    if (sendingEmail) return
    setSendingEmail(true)
    try {
      const res = await apiPost<ResellerEmailReply>('/api/resellers/email', {
        subject: emailSubject.trim(),
        body: emailBody,
      })
      setEmailOpen(false)
      setEmailSubject('')
      setEmailBody('')
      pushToast(resellerEmailResult(res, locale))
    } catch (err) {
      const info = extractErrorMessage(err, locale)
      pushToast({ title: translate(locale, 'xwhmAccounts.resellers.emailFailed'), description: info.message, tone: 'bad' })
    } finally {
      setSendingEmail(false)
    }
  }

  const handleUnsuspend = useCallback(async (reseller: ResellerRecord) => {
    try {
      const { failed } = await apiPost<ResellerSuspensionReply>(`/api/resellers/${reseller.id}/unsuspend`, {})
      pushToast(partialResult(locale, { title: translate(locale, 'xwhmAccounts.resellers.resellerUnsuspended'), description: reseller.username, failed }))
      await load()
    } catch (err) {
      const info = extractErrorMessage(err, locale)
      pushToast({ title: translate(locale, 'xwhmAccounts.common.couldNotUnsuspend'), description: info.message, tone: info.unknownOutcome ? 'warn' : 'bad' })
    }
  }, [load, locale, pushToast])

  const columns = useMemo<DataTableColumn<ResellerRecord>[]>(() => [
    {
      id: 'username',
      header: translate(locale, 'xwhmAccounts.common.reseller'),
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
            {r.contactEmail ? <Bdi>{r.contactEmail}</Bdi> : translate(locale, 'xwhmAccounts.resellers.noContactEmail')}
          </div>
        </div>
      ),
    },
    {
      id: 'accounts',
      header: translate(locale, 'xwhmAccounts.common.accounts'),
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
      header: translate(locale, 'xwhmAccounts.resellers.diskUsageCap'),
      mobileRole: 'secondary',
      cell: r => {
        const disk = usageById[r.id]?.disk
        const usedText = disk?.state === 'read' && disk.bytes !== null ? formatBytes(disk.bytes, locale) : '—'
        return (
          <span className="tabular-nums text-[13px] whitespace-nowrap">
            <Bdi>{usedText}</Bdi> / <Bdi>{formatMibLimit(r.totalDiskMb, locale)}</Bdi>
          </span>
        )
      },
    },
    {
      id: 'traffic',
      header: translate(locale, 'xwhmAccounts.resellers.trafficCap'),
      cell: r => {
        const traffic = usageById[r.id]?.traffic
        const usedText = traffic?.state === 'read' && traffic.bytes !== null ? formatBytes(traffic.bytes, locale) : '—'
        return (
          <span className="tabular-nums text-[13px] whitespace-nowrap">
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
            label={r.suspended ? translate(locale, 'xwhmAccounts.common.suspended') : t('common.active')}
          />
          {r.signIn === 'account' && (
            <StatusBadge tone="neutral" label={translate(locale, 'xwhmAccounts.resellers.signsInAsAccount')} />
          )}
          {r.signIn === 'none' && (
            <StatusBadge tone="bad" label={translate(locale, 'xwhmAccounts.resellers.cannotSignIn')} />
          )}
          {(r.oversell.disk || r.oversell.bandwidth || r.acl.includes('allow-oversell')) && (
            <StatusBadge tone="info" label={translate(locale, 'xwhmAccounts.resellers.oversell')} />
          )}
        </div>
      ),
    },
  ], [locale, t, ownedCountById, usageById, openEditDrawer])

  const rowActions = useMemo<RowAction<ResellerRecord>[]>(() => [
    {
      id: 'menu',
      action: r => (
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
                  label: translate(locale, 'xwhmAccounts.common.unsuspend'),
                  icon: <PlayCircle className="size-4" />,
                  onSelect: () => { void handleUnsuspend(r) },
                }
              : {
                  id: 'suspend',
                  label: translate(locale, 'xwhmAccounts.common.suspend'),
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
  ], [locale, t, openEditDrawer, handleUnsuspend])

  const pageTitle = tPage(surface, page.id, page.name)
  const sectionTitle = tSection(surface, section.id, section.name)

  // The privilege opens both totals; without it root opens each one here.
  const oversellSwitch = (
    label: 'allowDiskOverselling' | 'allowBandwidthOverselling',
    checked: boolean,
    onChange: (next: boolean) => void,
    byPrivilege: boolean,
  ) => (
    <Switch
      checked={checked || byPrivilege}
      onCheckedChange={onChange}
      disabled={byPrivilege}
      label={translate(locale, `xwhmAccounts.resellers.${label}`)}
      description={translate(locale, byPrivilege ? 'xwhmAccounts.resellers.oversellByPrivilege' : 'xwhmAccounts.resellers.oversellMeaning')}
    />
  )

  return (
    <div className="space-y-4">
      <PageHeader
        title={pageTitle}
        breadcrumbs={buildBreadcrumbs(surface, sectionTitle, pageTitle, page.route)}
        statusPill={<LiveReadState state={page.disposition ?? 'verified'} />}
        primaryAction={{
          label: translate(locale, 'xwhmAccounts.resellers.addReseller'),
          icon: <Plus className="size-4" />,
          onClick: () => setCreateOpen(true),
        }}
        secondaryActions={[
          {
            id: 'email-resellers',
            label: translate(locale, 'xwhmAccounts.resellers.emailAllResellers'),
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
          rowActions={rowActions}
          getRowId={r => r.id}
          getRowLabel={r => r.username}
          searchable
          searchPlaceholder={translate(locale, 'xwhmAccounts.resellers.searchResellers')}
          searchMatcher={(r, q) =>
            r.username.toLowerCase().includes(q) || (r.contactEmail?.toLowerCase().includes(q) ?? false)}
          toolbarExtra={
            <Button variant="secondary" size="sm" leadingIcon={<RefreshCw className="size-4" />} onClick={() => void load()}>
              {t('common.refresh')}
            </Button>
          }
          emptyTitle={translate(locale, 'xwhmAccounts.common.noResellersYet')}
          emptyDescription={translate(locale, 'xwhmAccounts.resellers.addResellerDelegateAccountCreation')}
          emptyAction={
            <Button variant="primary" size="sm" onClick={() => setCreateOpen(true)}>
              {translate(locale, 'xwhmAccounts.resellers.addReseller')}
            </Button>
          }
        />
      )}

      <Dialog
        open={createOpen}
        form={createForm}
        onOpenChange={(open) => { if (!open && !creating) setCreateOpen(false) }}
        title={translate(locale, 'xwhmAccounts.resellers.addReseller')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setCreateOpen(false)} disabled={creating}>
              {t('common.cancel')}
            </Button>
            <Button
              variant="primary"
              loading={creating}
              disabled={newLogin === 'account' && !newAccountId}
              onClick={() => void handleCreate()}
            >
              {t('common.create')}
            </Button>
          </>
        }
      >
        <div className="ds-form">
          <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
            <Field label={translate(locale, 'xwhmAccounts.resellers.login')} required>
              {({ id }) => (
                <Select
                  id={id}
                  value={newLogin}
                  onValueChange={value => setNewLogin(value as 'account' | 'own')}
                  options={[
                    { value: 'account', label: translate(locale, 'xwhmAccounts.resellers.loginAccount') },
                    { value: 'own', label: translate(locale, 'xwhmAccounts.resellers.loginOwn') },
                  ]}
                />
              )}
            </Field>
            {newLogin === 'account' ? (
              <Field
                label={translate(locale, 'xwhmAccounts.common.account')}
                name="accountId"
                hint={translate(locale, 'xwhmAccounts.resellers.loginAccountHint')}
                required
              >
                {({ id }) => (
                  <Combobox
                    id={id}
                    value={newAccountId}
                    onChange={setNewAccountId}
                    options={promotable}
                    placeholder={translate(locale, 'xwhmAccounts.resellers.chooseAccount')}
                    emptyMessage={translate(locale, 'xwhmAccounts.resellers.noAccountToPromote')}
                  />
                )}
              </Field>
            ) : (
              <Field
                label={t('auth.usernameLabel')}
                name="username"
                required
                problem={isUsername(newUsername.trim().toLowerCase()) ? null : t('forms.username')}
              >
                {({ id }) => <Input id={id} technicalLtr maxLength={16} value={newUsername} onChange={e => setNewUsername(e.target.value)} />}
              </Field>
            )}
            {newLogin === 'own' && (
              <Field
                label={t('auth.passwordLabel')}
                name="password"
                required
                problem={newPassword.length < PASSWORD_MIN ? t('auth.passwordMinLength') : null}
              >
                {({ id }) => (
                  <Input id={id} type="password" autoComplete="new-password" value={newPassword} onChange={e => setNewPassword(e.target.value)} onGenerate={setNewPassword} />
                )}
              </Field>
            )}
            <Field
              label={translate(locale, 'xwhmAccounts.common.contactEmail')}
              name="contactEmail"
              problem={isEmail(newEmail.trim()) ? null : t('forms.email')}
            >
              {({ id }) => <Input id={id} type="email" technicalLtr value={newEmail} onChange={e => setNewEmail(e.target.value)} />}
            </Field>
          </div>
          <div className="grid grid-cols-1 sm:grid-cols-3 gap-4">
            <Field label={translate(locale, 'xwhmAccounts.resellers.maxAccounts')} required problem={limitProblem(newMaxAccounts)}>
              {({ id }) => <Input id={id} technicalLtr value={newMaxAccounts} onChange={e => setNewMaxAccounts(e.target.value)} />}
            </Field>
            <Field label={translate(locale, 'xwhmAccounts.resellers.totalDiskMib')} required problem={limitProblem(newTotalDiskMb)}>
              {({ id }) => <Input id={id} technicalLtr value={newTotalDiskMb} onChange={e => setNewTotalDiskMb(e.target.value)} />}
            </Field>
            <Field label={translate(locale, 'xwhmAccounts.resellers.totalBwMib')} required problem={limitProblem(newTotalBandwidthMb)}>
              {({ id }) => <Input id={id} technicalLtr value={newTotalBandwidthMb} onChange={e => setNewTotalBandwidthMb(e.target.value)} />}
            </Field>
          </div>
          {oversellSwitch('allowDiskOverselling', newOversellDisk, setNewOversellDisk, newAcl.includes('allow-oversell'))}
          {oversellSwitch('allowBandwidthOverselling', newOversellBw, setNewOversellBw, newAcl.includes('allow-oversell'))}
          <fieldset className="border border-line rounded-control p-3 space-y-2">
            <legend className="px-1 text-[13px] font-semibold text-text">{translate(locale, 'xwhmAccounts.resellers.initialPrivileges')}</legend>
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
                  <span>{translate(locale, item.label)}</span>
                </label>
              ))}
            </div>
          </fieldset>
        </div>
      </Dialog>

      <Drawer
        open={editing !== null}
        form={editForm}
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
            <Field
              label={translate(locale, 'xwhmAccounts.common.contactEmail')}
              name="contactEmail"
              problem={isEmail(editEmail.trim()) ? null : t('forms.email')}
            >
              {({ id }) => <Input id={id} type="email" technicalLtr value={editEmail} onChange={e => setEditEmail(e.target.value)} />}
            </Field>
            <Field label={translate(locale, 'xwhmAccounts.resellers.maxAccountsNumberUnlimited')} required problem={limitProblem(editMaxAccounts)}>
              {({ id }) => <Input id={id} technicalLtr value={editMaxAccounts} onChange={e => setEditMaxAccounts(e.target.value)} />}
            </Field>
            <Field label={translate(locale, 'xwhmAccounts.resellers.totalDiskMibUnlimited')} required problem={limitProblem(editTotalDiskMb)}>
              {({ id }) => <Input id={id} technicalLtr value={editTotalDiskMb} onChange={e => setEditTotalDiskMb(e.target.value)} />}
            </Field>
            <Field label={translate(locale, 'xwhmAccounts.resellers.totalBandwidthMibMoUnlimited')} required problem={limitProblem(editTotalBwMb)}>
              {({ id }) => <Input id={id} technicalLtr value={editTotalBwMb} onChange={e => setEditTotalBwMb(e.target.value)} />}
            </Field>
            {oversellSwitch('allowDiskOverselling', editOversellDisk, setEditOversellDisk, editing.acl.includes('allow-oversell'))}
            {oversellSwitch('allowBandwidthOverselling', editOversellBw, setEditOversellBw, editing.acl.includes('allow-oversell'))}
          </div>
        )}
      </Drawer>

      <Dialog
        open={suspendTarget !== null}
        onOpenChange={(open) => { if (!open && !suspending) setSuspendTarget(null) }}
        title={translate(locale, 'xwhmAccounts.resellers.suspendReseller')}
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
                  const { failed } = await apiPost<ResellerSuspensionReply>(`/api/resellers/${suspendTarget.id}/suspend`, suspendReason.trim() ? { reason: suspendReason.trim() } : {})
                  setSuspendTarget(null)
                  pushToast(partialResult(locale, { title: translate(locale, 'xwhmAccounts.resellers.resellerSuspended'), description: suspendTarget.username, failed }))
                  await load()
                } catch (err) {
                  const info = extractErrorMessage(err, locale)
                  pushToast({ title: translate(locale, 'xwhmAccounts.resellers.suspendFailed'), description: info.message, tone: 'bad' })
                } finally {
                  setSuspending(false)
                }
              }}
            >
              {translate(locale, 'xwhmAccounts.common.suspend')}
            </Button>
          </>
        }
      >
        <Field label={translate(locale, 'xwhmAccounts.common.reasonOptional')}>
          {({ id }) => <Input id={id} value={suspendReason} onChange={e => setSuspendReason(e.target.value)} />}
        </Field>
      </Dialog>

      <ConfirmDialog
        reversible={false}
        open={deleteTarget !== null}
        onOpenChange={(open) => { if (!open) setDeleteTarget(null) }}
        title={translate(locale, 'xwhmAccounts.resellers.deleteReseller')}
        description={translate(locale, deleteTarget?.signIn === 'account'
          ? 'xwhmAccounts.resellers.accessRemovedAccountStays'
          : 'xwhmAccounts.resellers.resellerDeletedNoLongerSign')}
        targetLabel={deleteTarget?.username ?? ''}
        destructive
        confirmLabel={t('common.delete')}
        onConfirm={async () => {
          if (!deleteTarget) return
          await apiDelete(`/api/resellers/${deleteTarget.id}`)
          pushToast({ title: translate(locale, 'xwhmAccounts.resellers.resellerDeleted'), tone: 'ok' })
          await load()
        }}
      />

      <Dialog
        open={emailOpen}
        onOpenChange={(open) => { if (!open && !sendingEmail) setEmailOpen(false) }}
        title={translate(locale, 'xwhmAccounts.resellers.emailAllResellers')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setEmailOpen(false)} disabled={sendingEmail}>
              {t('common.cancel')}
            </Button>
            <Button variant="primary" loading={sendingEmail} onClick={() => void handleSendEmail()}>
              {translate(locale, 'xwhmAccounts.resellers.send')}
            </Button>
          </>
        }
      >
        <div className="ds-form">
          <Field label={translate(locale, 'xwhmAccounts.common.subject')} required>
            {({ id }) => <Input id={id} value={emailSubject} onChange={e => setEmailSubject(e.target.value)} maxLength={200} />}
          </Field>
          <Field label={translate(locale, 'xwhmAccounts.common.message')} required>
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
