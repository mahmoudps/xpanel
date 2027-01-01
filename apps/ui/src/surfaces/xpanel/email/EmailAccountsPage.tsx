import {
  Download,
  ExternalLink,
  HardDrive,
  KeyRound,
  Mail,
  PauseCircle,
  PlayCircle,
  Plus,
  RefreshCw,
  Send,
  Settings2,
  SlidersHorizontal,
  Smartphone,
  Trash2,
  Upload,
  Users,
} from 'lucide-react'
import { useMemo, useState } from 'react'
import { ActionMenu } from '../../../components/ActionMenu.tsx'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Form } from '../../../components/Form.tsx'
import { Card } from '../../../components/Card.tsx'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { DataTable, type DataTableBulkAction, type DataTableColumn, type RowAction } from '../../../components/DataTable.tsx'
import { Drawer } from '../../../components/Drawer.tsx'
import { EmptyState } from '../../../components/EmptyState.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Field } from '../../../components/Field.tsx'
import { Input } from '../../../components/Input.tsx'
import { Select } from '../../../components/Select.tsx'
import { TableSkeleton } from '../../../components/Skeleton.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { Switch } from '../../../components/Switch.tsx'
import { useAuth } from '../../../lib/auth-context.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { ApiError, apiDelete, apiGet, apiPatch, apiPost } from '../../../lib/api-client.ts'
import { formatBytes, formatNumber } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { isEmail } from '../../../lib/form-rules.ts'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { mailFolderLabel } from '../../../lib/mail-folders.ts'
import { AddressImport } from './AddressImport.tsx'
import {
  CopyButton,
  EmailPageShell,
  extractDomainList,
  getErrorDetail,
  launchXmailHandoff,
  LtrCode,
  QuotaBar,
} from './shared.tsx'
import type { DomainItem, ServiceUserItem, WorkspacePageProps } from './types.ts'
import { MailSendingBadge, MailSendingNotice, type MailSending } from '../../MailSending.tsx'
import { AppPasswords } from '../../AppPasswords.tsx'
import { MailImport } from '../../MailImport.tsx'
import { MailSharing } from './MailSharing.tsx'
import '../../mailbox-tools.ts'
import './messages.ts'

interface MailEndpoint {
  readonly protocol: string
  readonly port: number
  readonly security: string
}

interface ConnectDevicesResponse {
  readonly context: { readonly username: string; readonly mailboxes: readonly string[] }
  readonly mailbox: string | null
  readonly username: string | null
  readonly hostname: string | null
  readonly incoming: readonly MailEndpoint[]
  readonly outgoing: readonly MailEndpoint[]
  readonly authentication: string
  /** Null without a mailbox. */
  readonly sending: MailSending | null
  readonly downloads: readonly {
    readonly kind: 'autoconfig' | 'apple'
    readonly path: string
    readonly filename: string
  }[]
}

interface DiskUsageFolder {
  readonly name: string
  readonly messages: number
  readonly bytes: number
}

/** The folders of the one mailbox a request names; without a name the used space of all, null where it could not be measured. */
interface DiskUsageResponse {
  readonly mailboxes?: readonly { readonly mailbox: string; readonly totalBytes: number | null }[]
  readonly mailbox?: string
  readonly totalBytes?: number
  readonly folders?: readonly DiskUsageFolder[]
}

export function EmailAccountsPage(props: WorkspacePageProps) {
  const { locale, t, tPage } = useI18n()
  const { pushToast } = useToast()
  const { me } = useAuth()
  const canReadDomains = me?.disabledFeatures?.includes('domains') === false
  const canConnectDevices = me?.disabledFeatures?.includes('connect-devices') === false
  const canReadUsage = me?.disabledFeatures?.includes('email-disk-usage') === false

  const { data, loading, error: loadError, reload: loadData } = useLiveResource(async (signal) => {
    const [usersRes, domainsRes] = await Promise.all([
      apiGet<{ serviceUsers?: ServiceUserItem[] }>('/api/service-users', { signal }),
      canReadDomains ? apiGet<unknown>('/api/domains', { signal }) : null,
    ])
    return {
      users: Array.isArray(usersRes.serviceUsers) ? usersRes.serviceUsers : [],
      domains: domainsRes ? extractDomainList(domainsRes) : [],
    }
  }, { topics: ['state', 'job'], deps: [canReadDomains] })
  // Beside the list, which does not wait for the mailboxes to be measured.
  const { data: usage, loading: usageLoading, apply: applyUsage } = useLiveResource(
    async signal => canReadUsage ? apiGet<DiskUsageResponse>('/api/account/email/disk-usage', { signal }) : null,
    { topics: ['state'], deps: [canReadUsage] },
  )
  const usageByLogin = useMemo(
    () => new Map(usage?.mailboxes?.map(row => [row.mailbox, row.totalBytes === null ? null : row.totalBytes / 1024 ** 2])),
    [usage],
  )
  const error = useMemo(
    () => (loadError ? getErrorDetail(loadError, t('states.errorDefaultBody')) : null),
    [loadError, t],
  )
  const users = useMemo(() => data?.users ?? [], [data])
  const domains = useMemo<DomainItem[]>(() => data?.domains ?? [], [data])
  const [domainFilter, setDomainFilter] = useState<string>('all')
  const [statusFilter, setStatusFilter] = useState<string>('email')
  const [handoffBusyLogin, setHandoffBusyLogin] = useState<string | null>(null)
  const handedOff = Boolean(me?.impersonation)
  const [tool, setTool] = useState<{ readonly kind: 'passwords' | 'sharing' | 'import'; readonly user: ServiceUserItem } | null>(null)

  // Create mailbox drawer
  const [createOpen, setCreateOpen] = useState(false)
  const [importOpen, setImportOpen] = useState(false)
  const [createLocalPart, setCreateLocalPart] = useState('')
  const [createDomainChoice, setCreateDomainId] = useState('')
  const createDomainId = createDomainChoice || (domains[0]?.id ?? '')
  const [createPassword, setCreatePassword] = useState('')
  const [createUnlimited, setCreateUnlimited] = useState(false)
  const [createQuotaMb, setCreateQuotaMb] = useState('1024')
  const [createPending, setCreatePending] = useState(false)
  const [createError, setCreateError] = useState<string | null>(null)

  // Edit quota / password drawer
  const [editUser, setEditUser] = useState<ServiceUserItem | null>(null)
  const [editMode, setEditMode] = useState<'quota' | 'password'>('quota')
  const [editQuotaMb, setEditQuotaMb] = useState('1024')
  const [editUnlimited, setEditUnlimited] = useState(false)
  const [editPassword, setEditPassword] = useState('')
  const [editPending, setEditPending] = useState(false)
  const [editError, setEditError] = useState<string | null>(null)

  // Client setup drawer
  const [setupLogin, setSetupLogin] = useState<string | null>(null)
  const [setupLoading, setSetupLoading] = useState(false)
  const [setupError, setSetupError] = useState<string | null>(null)
  const [setupData, setSetupData] = useState<ConnectDevicesResponse | null>(null)
  const [sendToEmail, setSendToEmail] = useState('')
  const [sendPending, setSendPending] = useState(false)

  // Disk usage drawer
  const [diskLogin, setDiskLogin] = useState<string | null>(null)
  const [diskLoading, setDiskLoading] = useState(false)
  const [diskError, setDiskError] = useState<{ message: string; hostGated: boolean } | null>(null)
  const [diskData, setDiskData] = useState<DiskUsageResponse | null>(null)
  const [cleanupPreset, setCleanupPreset] = useState('trash_30d')
  const [cleanupPending, setCleanupPending] = useState(false)

  // Delete confirmation
  const [deleteTarget, setDeleteTarget] = useState<ServiceUserItem | null>(null)

  const filteredUsers = useMemo(() => {
    return users.filter((u) => {
      if (statusFilter === 'email' && !u.services.email) return false
      if (statusFilter === 'paused' && u.services.email) return false
      if (domainFilter !== 'all') {
        const at = u.login.indexOf('@')
        const dom = at >= 0 ? u.login.slice(at + 1).toLowerCase() : ''
        if (dom !== domainFilter.toLowerCase()) return false
      }
      return true
    })
  }, [users, statusFilter, domainFilter])

  const handleOpenWebmail = async (login: string) => {
    setHandoffBusyLogin(login)
    const result = await launchXmailHandoff(login)
    setHandoffBusyLogin(null)
    if (result.ok) {
      pushToast({
        title: t('xpanelEmail.emailAccounts.webmailOpenedNewTab'),
        description: t('xpanelEmail.emailAccounts.onetimeXmailHandoffLinkUsed'),
        tone: 'ok',
      })
    } else {
      pushToast({
        title: t('xpanelEmail.emailAccounts.couldNotOpenWebmail'),
        description: result.message ?? t('xpanelEmail.emailAccounts.checkXmailConfiguredMailboxActive'),
        tone: 'bad',
      })
    }
  }

  const handleCreateMailbox = async (e: React.FormEvent) => {
    e.preventDefault()
    if (createPending) return
    const local = createLocalPart.trim().toLowerCase()
    if (!local || !createDomainId) {
      setCreateError(t('xpanelEmail.emailAccounts.enterMailboxNameChooseDomain'))
      return
    }
    if (createPassword.length < 8) {
      setCreateError(t('xpanelEmail.emailAccounts.passwordMustLeast8Characters'))
      return
    }
    const selectedDomainName = domains.find(d => d.id === createDomainId)?.name ?? ''
    if (!selectedDomainName) {
      setCreateError(t('xpanelEmail.emailAccounts.chooseValidDomain'))
      return
    }
    const quotaValue = createUnlimited ? 'unlimited' : Math.max(1, Math.round(Number(createQuotaMb) || 1024))
    setCreatePending(true)
    setCreateError(null)
    try {
      await apiPost('/api/service-users', {
        localPart: local,
        domainId: createDomainId,
        login: `${local}@${selectedDomainName}`,
        password: createPassword,
        services: { email: true, ftp: false, webdisk: false },
        mailboxQuotaMb: quotaValue,
      })
      pushToast({
        title: t('xpanelEmail.emailAccounts.mailboxCreated'),
        description: `${local}@${selectedDomainName}`,
        tone: 'ok',
      })
      setCreateOpen(false)
      setCreateLocalPart('')
      setCreatePassword('')
      setCreateUnlimited(false)
      setCreateQuotaMb('1024')
      await loadData()
    } catch (err) {
      setCreateError(getErrorDetail(err, t('states.errorDefaultBody')).message)
    } finally {
      setCreatePending(false)
    }
  }

  const openEditDrawer = (user: ServiceUserItem, mode: 'quota' | 'password') => {
    setEditUser(user)
    setEditMode(mode)
    setEditUnlimited(user.mailboxQuotaMb === 'unlimited')
    setEditQuotaMb(typeof user.mailboxQuotaMb === 'number' ? String(user.mailboxQuotaMb) : '1024')
    setEditPassword('')
    setEditError(null)
  }

  const handleSaveEdit = async (e: React.FormEvent) => {
    e.preventDefault()
    if (!editUser || editPending) return
    setEditPending(true)
    setEditError(null)
    try {
      if (editMode === 'quota') {
        const nextQuota = editUnlimited ? 'unlimited' : Math.max(1, Math.round(Number(editQuotaMb) || 1024))
        await apiPatch(`/api/service-users/${encodeURIComponent(editUser.id)}`, {
          mailboxQuotaMb: nextQuota,
        })
        pushToast({
          title: t('xpanelEmail.emailAccounts.quotaUpdated'),
          description: editUser.login,
          tone: 'ok',
        })
      } else {
        if (editPassword.length < 8) {
          setEditError(t('xpanelEmail.emailAccounts.passwordMustLeast8Characters'))
          setEditPending(false)
          return
        }
        await apiPatch(`/api/service-users/${encodeURIComponent(editUser.id)}`, {
          password: editPassword,
        })
        pushToast({
          title: t('xpanelEmail.emailAccounts.mailboxPasswordUpdated'),
          description: editUser.login,
          tone: 'ok',
        })
      }
      setEditUser(null)
      await loadData()
    } catch (err) {
      setEditError(getErrorDetail(err, t('states.errorDefaultBody')).message)
    } finally {
      setEditPending(false)
    }
  }

  const handleToggleEmailService = async (user: ServiceUserItem, enable: boolean) => {
    try {
      await apiPatch(`/api/service-users/${encodeURIComponent(user.id)}`, {
        services: { ...user.services, email: enable },
      })
      pushToast({
        title: enable
          ? t('xpanelEmail.emailAccounts.mailboxResumed')
          : t('xpanelEmail.emailAccounts.mailboxSuspended'),
        description: user.login,
        tone: 'ok',
      })
      await loadData()
    } catch (err) {
      pushToast({
        title: t('xpanelEmail.emailAccounts.couldNotUpdateMailboxState'),
        description: getErrorDetail(err, t('states.errorDefaultBody')).message,
        tone: 'bad',
      })
    }
  }

  const openClientSetup = async (login: string) => {
    setSetupLogin(login)
    setSetupLoading(true)
    setSetupError(null)
    setSetupData(null)
    setSendToEmail('')
    try {
      const data = await apiGet<ConnectDevicesResponse>(
        `/api/account/email/connect-devices?mailbox=${encodeURIComponent(login)}`,
      )
      setSetupData(data)
    } catch (err) {
      setSetupError(getErrorDetail(err, t('states.errorDefaultBody')).message)
    } finally {
      setSetupLoading(false)
    }
  }

  const handleSendInstructions = async (e: React.FormEvent) => {
    e.preventDefault()
    if (!setupLogin || sendPending) return
    setSendPending(true)
    try {
      await apiPost('/api/account/email/connect-devices/send-instructions', {
        mailbox: setupLogin,
        email: sendToEmail.trim(),
      })
      pushToast({
        title: t('xpanelEmail.emailAccounts.setupInstructionsSent'),
        description: sendToEmail.trim(),
        tone: 'ok',
      })
      setSendToEmail('')
    } catch (err) {
      pushToast({
        title: t('xpanelEmail.emailAccounts.couldNotSendInstructions'),
        description: getErrorDetail(err, t('states.errorDefaultBody')).message,
        tone: 'bad',
      })
    } finally {
      setSendPending(false)
    }
  }

  const openDiskUsage = async (login: string) => {
    setDiskLogin(login)
    setDiskLoading(true)
    setDiskError(null)
    setDiskData(null)
    try {
      const data = await apiGet<DiskUsageResponse>(
        `/api/account/email/disk-usage?mailbox=${encodeURIComponent(login)}`,
      )
      setDiskData(data)
      applyUsage(current => current && {
        mailboxes: current.mailboxes?.map(row => row.mailbox === data.mailbox ? { ...row, totalBytes: data.totalBytes ?? null } : row),
      })
    } catch (err) {
      setDiskError({
        message: getErrorDetail(err, t('xpanelEmail.emailAccounts.diskUsageRequiresActiveHost')).message,
        hostGated: err instanceof ApiError && err.hostGated,
      })
    } finally {
      setDiskLoading(false)
    }
  }

  const handleRunCleanup = async () => {
    if (!diskLogin || cleanupPending) return
    setCleanupPending(true)
    try {
      await apiPost('/api/account/email/disk-usage/cleanup', {
        mailbox: diskLogin,
        preset: cleanupPreset,
      })
      pushToast({
        title: t('xpanelEmail.emailAccounts.mailboxCleanupCompleted'),
        description: diskLogin,
        tone: 'ok',
      })
      await openDiskUsage(diskLogin)
    } catch (err) {
      const failure = getErrorDetail(err, t('states.errorDefaultBody'))
      pushToast({
        title: t('states.actionFailed', { action: t('xpanelEmail.emailAccounts.runCleanup') }),
        description: failure.message,
        tone: failure.unknownOutcome ? 'warn' : 'bad',
      })
    } finally {
      setCleanupPending(false)
    }
  }

  const bulkActions = useMemo<DataTableBulkAction<ServiceUserItem>[]>(() => [
    {
      id: 'suspend',
      label: t('xpanelEmail.emailAccounts.suspendEmail'),
      onAction: (selected) => {
        void (async () => {
          for (const row of selected) {
            if (row.services.email) {
              await handleToggleEmailService(row, false)
            }
          }
        })()
      },
    },
    {
      id: 'resume',
      label: t('xpanelEmail.emailAccounts.resumeEmail'),
      onAction: (selected) => {
        void (async () => {
          for (const row of selected) {
            if (!row.services.email) {
              await handleToggleEmailService(row, true)
            }
          }
        })()
      },
    },
  ], [t])

  const columns = useMemo<DataTableColumn<ServiceUserItem>[]>(() => [
    {
      id: 'login',
      header: t('xpanelEmail.common.mailbox'),
      sortValue: row => row.login,
      mobileRole: 'primary',
      className: 'sm:min-w-36',
      cell: row => (
        <div className="min-w-0 space-y-1">
          <div className="font-medium text-text wrap-anywhere">
            <LtrCode>{row.login}</LtrCode>
          </div>
          <div className="flex flex-wrap items-center gap-1.5">
            {row.services.email && <StatusBadge tone="info" label={t('xpanelEmail.emailAccounts.email')} />}
            {row.services.ftp && <StatusBadge tone="neutral" label="FTP" />}
            {row.services.webdisk && <StatusBadge tone="neutral" label={t('xpanelEmail.emailAccounts.webDisk')} />}
          </div>
        </div>
      ),
    },
    {
      id: 'quota',
      header: t('xpanelEmail.emailAccounts.quota'),
      sortValue: row => (row.mailboxQuotaMb === 'unlimited' ? Number.MAX_SAFE_INTEGER : row.mailboxQuotaMb),
      mobileRole: 'metric',
      cell: row => (
        <QuotaBar
          usedMb={usageLoading ? undefined : usageByLogin.get(row.login.toLowerCase()) ?? null}
          quotaMb={row.mailboxQuotaMb}
          label={t('xpanelEmail.emailAccounts.quotaLogin', { login: row.login })}
        />
      ),
    },
    {
      id: 'status',
      header: t('common.status'),
      sortValue: row => (row.services.email ? 1 : 0),
      mobileRole: 'secondary',
      cell: row => (
        <StatusBadge
          tone={row.services.email ? 'ok' : 'warn'}
          label={row.services.email ? t('common.active') : t('xpanelEmail.emailAccounts.suspended')}
        />
      ),
    },
  ], [t, usageByLogin, usageLoading])

  const rowActions: readonly RowAction<ServiceUserItem>[] = [
    {
      id: 'webmail',
      action: row => (
        <Button
          variant="secondary"
          size="sm"
          leadingIcon={<ExternalLink className="size-3.5" />}
          disabled={!row.services.email || handedOff}
          title={handedOff ? t('xpanelEmail.emailAccounts.webmailOpensOnlyWhenAccount') : undefined}
          loading={handoffBusyLogin === row.login}
          onClick={() => {
            void handleOpenWebmail(row.login)
          }}
        >
          {t('xpanelEmail.emailAccounts.openWebmail')}
        </Button>
      ),
    },
    {
      id: 'devices',
      action: row => canConnectDevices && (
        <Button
          variant="ghost"
          size="sm"
          leadingIcon={<Settings2 className="size-3.5" />}
          disabled={!row.services.email}
          onClick={() => {
            void openClientSetup(row.login)
          }}
        >
          {t('xpanelEmail.emailAccounts.devices')}
        </Button>
      ),
    },
    {
      id: 'menu',
      action: row => (
        <ActionMenu
          items={[
            {
              id: 'quota',
              label: t('xpanelEmail.emailAccounts.editQuota'),
              icon: <SlidersHorizontal className="size-4" />,
              onSelect: () => openEditDrawer(row, 'quota'),
            },
            {
              id: 'password',
              label: t('xpanelEmail.emailAccounts.changePassword'),
              icon: <KeyRound className="size-4" />,
              onSelect: () => openEditDrawer(row, 'password'),
            },
            {
              id: 'devices-passwords',
              label: t('mailboxTools.appPasswords.title'),
              icon: <Smartphone className="size-4" />,
              disabled: !row.services.email,
              onSelect: () => setTool({ kind: 'passwords', user: row }),
            },
            {
              id: 'share',
              label: t('mailboxTools.sharing.title'),
              icon: <Users className="size-4" />,
              disabled: !row.services.email,
              onSelect: () => setTool({ kind: 'sharing', user: row }),
            },
            {
              id: 'import-mail',
              label: t('mailboxTools.mailImport.title'),
              icon: <Download className="size-4" />,
              disabled: !row.services.email,
              onSelect: () => setTool({ kind: 'import', user: row }),
            },
            {
              id: 'toggle',
              label: row.services.email ? t('xpanelEmail.emailAccounts.suspendEmail') : t('xpanelEmail.emailAccounts.resumeEmail'),
              icon: row.services.email ? <PauseCircle className="size-4" /> : <PlayCircle className="size-4" />,
              onSelect: () => {
                void handleToggleEmailService(row, !row.services.email)
              },
            },
            {
              id: 'disk',
              label: t('xpanelEmail.emailAccounts.diskUsageCleanup'),
              icon: <HardDrive className="size-4" />,
              disabled: !row.services.email,
              onSelect: () => {
                void openDiskUsage(row.login)
              },
            },
            {
              id: 'delete',
              label: t('common.delete'),
              icon: <Trash2 className="size-4" />,
              destructive: true,
              onSelect: () => setDeleteTarget(row),
            },
          ].filter(item => item.id !== 'disk' || canReadUsage)}
        />
      ),
    },
  ]

  const domainOptions = useMemo(
    () => [
      { value: 'all', label: t('xpanelEmail.emailAccounts.allDomains') },
      ...domains.map(d => ({ value: d.name, label: d.name })),
    ],
    [domains, t],
  )

  return (
    <EmailPageShell
      {...props}
      primaryAction={{
        label: t('xpanelEmail.emailAccounts.createMailbox'),
        icon: <Plus className="size-4" />,
        disabled: domains.length === 0,
        onClick: () => {
          setCreateError(null)
          setCreateOpen(true)
        },
      }}
      secondaryActions={[
        {
          id: 'import',
          label: t('xpanelEmail.common.importAddresses'),
          icon: <Upload className="size-4" />,
          disabled: domains.length === 0,
          onSelect: () => setImportOpen(true),
        },
        ...(me?.webmailUrl ? [{
          id: 'webmail',
          label: t('xpanelEmail.emailAccounts.openXmailSignIn'),
          icon: <ExternalLink className="size-4" />,
          onSelect: () => { window.open(me.webmailUrl!, '_blank', 'noopener') },
        }] : []),
        {
          id: 'refresh',
          label: t('common.refresh'),
          icon: <RefreshCw className="size-4" />,
          onSelect: () => {
            void loadData()
          },
        },
      ]}
    >
      {loading ? (
        <TableSkeleton rows={5} columns={4} />
      ) : error ? (
        <ErrorState
          message={error.message}
          unknownOutcome={error.unknownOutcome}
          onRetry={loadData}
        />
      ) : (
        <DataTable
          rows={filteredUsers}
          columns={columns}
          rowActions={rowActions}
          getRowId={row => row.id}
          getRowLabel={row => row.login}
          selectable
          bulkActions={bulkActions}
          searchable
          searchPlaceholder={t('xpanelEmail.emailAccounts.searchMailboxes')}
          searchMatcher={(row, q) => row.login.toLowerCase().includes(q)}
          scrollRegionLabel={tPage(props.surface, props.page.id, props.page.name)}
          emptyTitle={t('xpanelEmail.emailAccounts.noEmailAccountsYet')}
          emptyDescription={t('xpanelEmail.emailAccounts.createFirstMailboxReceiveMail')}
          emptyAction={
            <Button
              variant="primary"
              size="sm"
              leadingIcon={<Plus className="size-4" />}
              disabled={domains.length === 0}
              onClick={() => setCreateOpen(true)}
            >
              {t('xpanelEmail.emailAccounts.createMailbox')}
            </Button>
          }
          toolbarExtra={
            <div className="flex flex-wrap items-center gap-2">
              <Select
                ariaLabel={t('xpanelEmail.emailAccounts.filterDomain')}
                value={domainFilter}
                onValueChange={setDomainFilter}
                options={domainOptions}
                className="min-w-[160px]"
              />
              <Select
                ariaLabel={t('xpanelEmail.emailAccounts.filterStatus')}
                value={statusFilter}
                onValueChange={setStatusFilter}
                options={[
                  { value: 'email', label: t('xpanelEmail.emailAccounts.activeEmail') },
                  { value: 'paused', label: t('xpanelEmail.emailAccounts.suspendedOther') },
                  { value: 'all', label: t('common.all') },
                ]}
                className="min-w-[150px]"
              />
            </div>
          }
        />
      )}

      {/* Create Mailbox Drawer */}
      <Drawer
        open={createOpen}
        onOpenChange={setCreateOpen}
        title={t('xpanelEmail.emailAccounts.createMailboxTitle')}
        description={t('xpanelEmail.emailAccounts.createEmailAddressUnderOne')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setCreateOpen(false)} disabled={createPending}>
              {t('common.cancel')}
            </Button>
            <Button
              type="submit"
              form="create-mailbox-form"
              variant="primary"
              loading={createPending}
              disabled={domains.length === 0}
            >
              {t('xpanelEmail.emailAccounts.createMailboxButton')}
            </Button>
          </>
        }
      >
        <Form id="create-mailbox-form" className="ds-form" onSubmit={e => { void handleCreateMailbox(e) }}>
          <Field label={t('xpanelEmail.emailAccounts.username')} required>
            {({ id, invalid }) => (
              <Input
                id={id}
                value={createLocalPart}
                onChange={e => setCreateLocalPart(e.target.value)}
                placeholder="info"
                technicalLtr
                aria-invalid={invalid || undefined}
                required
              />
            )}
          </Field>

          <Field label={t('xpanelEmail.common.domain')} required>
            {({ id }) => (
              <Select
                id={id}
                value={createDomainId}
                onValueChange={setCreateDomainId}
                options={domains.map(d => ({ value: d.id, label: d.name }))}
                placeholder={t('xpanelEmail.emailAccounts.selectDomain')}
              />
            )}
          </Field>

          <Field
            label={t('xpanelEmail.emailAccounts.password')}
            required
            hint={t('xpanelEmail.emailAccounts.minimum8CharactersKeepStrong')}
          >
            {({ id }) => (
              <Input
                id={id}
                type="password"
                technicalLtr
                value={createPassword}
                onChange={e => setCreatePassword(e.target.value)}
                autoComplete="new-password"
                minLength={8}
                required
                onGenerate={setCreatePassword}
              />
            )}
          </Field>

          <Switch
            checked={createUnlimited}
            onCheckedChange={setCreateUnlimited}
            label={t('xpanelEmail.emailAccounts.unlimitedQuota')}
            description={t('xpanelEmail.emailAccounts.stillBoundedOverallAccountDisk')}
          />

          {!createUnlimited && (
            <Field label={t('xpanelEmail.emailAccounts.mailboxQuotaMib')} required>
              {({ id }) => (
                <Input
                  id={id}
                  type="number"
                  min={1}
                  step={1}
                  technicalLtr
                  value={createQuotaMb}
                  onChange={e => setCreateQuotaMb(e.target.value)}
                  required
                />
              )}
            </Field>
          )}

          {createError && <ErrorState message={createError} />}
        </Form>
      </Drawer>

      {/* Edit Quota / Password Drawer */}
      <Drawer
        open={Boolean(editUser)}
        onOpenChange={(open) => {
          if (!open) setEditUser(null)
        }}
        title={
          editMode === 'quota'
            ? t('xpanelEmail.emailAccounts.editMailboxQuota')
            : t('xpanelEmail.emailAccounts.changeMailboxPassword')
        }
        description={editUser?.login}
        footer={
          <>
            <Button variant="secondary" onClick={() => setEditUser(null)} disabled={editPending}>
              {t('common.cancel')}
            </Button>
            <Button type="submit" form="edit-mailbox-form" variant="primary" loading={editPending}>
              {t('common.save')}
            </Button>
          </>
        }
      >
        <Form id="edit-mailbox-form" className="ds-form" onSubmit={e => { void handleSaveEdit(e) }}>
          {editMode === 'quota' ? (
            <>
              <Switch
                checked={editUnlimited}
                onCheckedChange={setEditUnlimited}
                label={t('xpanelEmail.emailAccounts.unlimitedQuotaLabel')}
              />
              {!editUnlimited && (
                <Field label={t('xpanelEmail.emailAccounts.mailboxQuotaMibLabel')} required>
                  {({ id }) => (
                    <Input
                      id={id}
                      type="number"
                      min={1}
                      step={1}
                      technicalLtr
                      value={editQuotaMb}
                      onChange={e => setEditQuotaMb(e.target.value)}
                      required
                    />
                  )}
                </Field>
              )}
            </>
          ) : (
            <Field label={t('xpanelEmail.emailAccounts.newPassword')} required>
              {({ id }) => (
                <Input
                  id={id}
                  type="password"
                  technicalLtr
                  value={editPassword}
                  onChange={e => setEditPassword(e.target.value)}
                  minLength={8}
                  autoComplete="new-password"
                  required
                  onGenerate={setEditPassword}
                />
              )}
            </Field>
          )}
          {editError && <ErrorState message={editError} />}
        </Form>
      </Drawer>

      {/* IMAP / SMTP Client Config Drawer */}
      <Drawer
        open={Boolean(setupLogin)}
        onOpenChange={(open) => {
          if (!open) setSetupLogin(null)
        }}
        title={t('xpanelEmail.emailAccounts.mailClientSettingsImapSmtp')}
        description={setupLogin ?? undefined}
      >
        {setupLoading ? (
          <TableSkeleton rows={3} columns={2} />
        ) : setupError ? (
          <ErrorState message={setupError} onRetry={() => { if (setupLogin) return openClientSetup(setupLogin) }} />
        ) : setupData ? (
          <div className="space-y-6">
            <Card className="space-y-3">
              <div className="flex items-center justify-between gap-2">
                <span className="text-[13px] text-muted">{t('xpanelEmail.emailAccounts.username')}</span>
                <div className="flex items-center gap-1">
                  <LtrCode>{setupData.username ?? setupLogin}</LtrCode>
                  <CopyButton value={setupData.username ?? setupLogin ?? ''} />
                </div>
              </div>
              <div className="flex items-center justify-between gap-2">
                <span className="text-[13px] text-muted">{t('xpanelEmail.emailAccounts.mailServerHostname')}</span>
                <div className="flex items-center gap-1">
                  <LtrCode>{setupData.hostname ?? t('xpanelEmail.common.notConfigured')}</LtrCode>
                  {setupData.hostname && <CopyButton value={setupData.hostname} />}
                </div>
              </div>
              <div className="flex items-center justify-between gap-2">
                <span className="text-[13px] text-muted">{t('xpanelEmail.emailAccounts.authentication')}</span>
                <span className="text-[13px] font-medium text-text">{t('xpanelEmail.emailAccounts.normalPasswordTls')}</span>
              </div>
            </Card>

            <div className="space-y-3">
              <h3 className="text-[16px] leading-[24px] font-semibold text-text">
                {t('xpanelEmail.emailAccounts.incomingImap')}
              </h3>
              <div className="space-y-2">
                {setupData.incoming.map(ep => (
                  <div
                    key={`${ep.protocol}-${ep.port}`}
                    className="flex items-center justify-between gap-2 rounded-control border border-line bg-subtle px-3 py-2 text-[13px]"
                  >
                    <span className="font-medium text-text">{ep.protocol.toUpperCase()}</span>
                    <div className="flex items-center gap-3 tabular-nums">
                      <LtrCode>{ep.port}</LtrCode>
                      <StatusBadge tone="ok" label={ep.security === 'implicit-tls' ? 'SSL/TLS' : 'STARTTLS'} />
                    </div>
                  </div>
                ))}
              </div>
            </div>

            <div className="space-y-3">
              <h3 className="text-[16px] leading-[24px] font-semibold text-text">
                {t('xpanelEmail.emailAccounts.outgoingSmtp')}
              </h3>
              {setupData.sending && <MailSendingNotice sending={setupData.sending} />}
              <div className="space-y-2">
                {setupData.outgoing.map(ep => (
                  <div
                    key={`${ep.protocol}-${ep.port}`}
                    className="flex items-center justify-between gap-2 rounded-control border border-line bg-subtle px-3 py-2 text-[13px]"
                  >
                    <span className="font-medium text-text">{ep.protocol.toUpperCase()}</span>
                    <div className="flex items-center gap-3 tabular-nums">
                      <LtrCode>{ep.port}</LtrCode>
                      <StatusBadge tone={setupData.sending?.state === 'open' ? 'ok' : 'neutral'} label={ep.security === 'implicit-tls' ? 'SSL/TLS' : 'STARTTLS'} />
                    </div>
                  </div>
                ))}
                {setupData.sending && (
                  <div className="flex items-center justify-between gap-2 text-[13px]">
                    <span className="text-muted">{t('mailSending.label')}</span>
                    <MailSendingBadge sending={setupData.sending} />
                  </div>
                )}
              </div>
            </div>

            {setupData.downloads.length > 0 && (
              <div className="space-y-2">
                <h3 className="text-[16px] leading-[24px] font-semibold text-text">
                  {t('xpanelEmail.emailAccounts.configurationProfiles')}
                </h3>
                <div className="flex flex-wrap gap-2">
                  {setupData.downloads.map(dl => (
                    <a
                      key={dl.kind}
                      href={dl.path}
                      download={dl.filename}
                      className="ds-btn ds-btn--secondary ds-btn--sm"
                    >
                      {dl.kind === 'apple'
                        ? t('xpanelEmail.emailAccounts.appleMailProfileMobileconfig')
                        : t('xpanelEmail.emailAccounts.thunderbirdAutoconfigXml')}
                    </a>
                  ))}
                </div>
              </div>
            )}

            <Form className="ds-form pt-4 border-t border-line" onSubmit={e => { void handleSendInstructions(e) }}>
              <Field label={t('xpanelEmail.emailAccounts.emailInstructions')} required problem={isEmail(sendToEmail.trim()) ? null : t('forms.email')}>
                {({ id }) => (
                  <div className="flex flex-wrap items-center gap-2">
                    <Input
                      id={id}
                      type="email"
                      technicalLtr
                      value={sendToEmail}
                      onChange={e => setSendToEmail(e.target.value)}
                      placeholder="user@example.com"
                      className="flex-1 min-w-[200px]"
                    />
                    <Button type="submit" variant="primary" size="md" leadingIcon={<Send className="size-4" />} loading={sendPending}>
                      {t('xpanelEmail.emailAccounts.send')}
                    </Button>
                  </div>
                )}
              </Field>
            </Form>
          </div>
        ) : (
          <EmptyState title={t('xpanelEmail.emailAccounts.noClientSettingsAvailable')} />
        )}
      </Drawer>

      {/* Disk Usage Drawer */}
      <Drawer
        open={Boolean(diskLogin)}
        onOpenChange={(open) => {
          if (!open) setDiskLogin(null)
        }}
        title={t('xpanelEmail.emailAccounts.mailboxDiskUsageCleanup')}
        description={diskLogin ?? undefined}
      >
        {diskLoading ? (
          <TableSkeleton rows={4} columns={3} />
        ) : diskError ? (
          <ErrorState message={diskError.message} hostGated={diskError.hostGated} onRetry={() => { if (diskLogin) return openDiskUsage(diskLogin) }} />
        ) : diskData ? (
          <div className="space-y-4">
            {typeof diskData.totalBytes === 'number' && (
              <div className="flex items-center justify-between rounded-control border border-line bg-subtle px-4 py-3">
                <span className="text-[13px] text-text-2">{t('xpanelEmail.emailAccounts.totalUsed')}</span>
                <span className="font-semibold text-text tabular-nums">
                  <Bdi>{formatBytes(diskData.totalBytes, locale)}</Bdi>
                </span>
              </div>
            )}
            {Array.isArray(diskData.folders) && diskData.folders.length > 0 ? (
              <div className="space-y-2">
                {diskData.folders.map(folder => (
                  <div key={folder.name} className="flex items-center justify-between rounded-control border border-line px-3 py-2 text-[13px]">
                    <div className="flex items-center gap-2">
                      <Mail className="size-4 text-muted" aria-hidden="true" />
                      <LtrCode>{mailFolderLabel(folder.name, locale)}</LtrCode>
                    </div>
                    <div className="flex items-center gap-4 tabular-nums text-text-2">
                      <span>{t('xpanelEmail.emailAccounts.messagesCount', { count: formatNumber(folder.messages, locale) })}</span>
                      <span className="font-medium text-text"><Bdi>{formatBytes(folder.bytes, locale)}</Bdi></span>
                    </div>
                  </div>
                ))}
              </div>
            ) : (
              <EmptyState title={t('xpanelEmail.emailAccounts.noFoldersReported')} />
            )}

            <div className="pt-4 border-t border-line space-y-3">
              <Field label={t('xpanelEmail.emailAccounts.cleanupPreset')}>
                {({ id }) => (
                  <Select
                    id={id}
                    value={cleanupPreset}
                    onValueChange={setCleanupPreset}
                    options={[
                      { value: 'trash_30d', label: t('xpanelEmail.emailAccounts.purgeTrashOlder30Days') },
                      { value: 'spam_30d', label: t('xpanelEmail.emailAccounts.purgeSpamOlder30Days') },
                      { value: 'trash_all', label: t('xpanelEmail.emailAccounts.emptyTrash') },
                      { value: 'spam_all', label: t('xpanelEmail.emailAccounts.emptySpamFolder') },
                    ]}
                  />
                )}
              </Field>
              <Button variant="danger" size="sm" loading={cleanupPending} onClick={() => { void handleRunCleanup() }}>
                {t('xpanelEmail.emailAccounts.runCleanup')}
              </Button>
            </div>
          </div>
        ) : null}
      </Drawer>

      <AddressImport open={importOpen} onOpenChange={setImportOpen} onImported={loadData} />

      {tool?.kind === 'passwords' && (
        <Drawer
          open
          onOpenChange={open => { if (!open) setTool(null) }}
          title={t('mailboxTools.appPasswords.title')}
          description={<LtrCode className="wrap-anywhere">{tool.user.login}</LtrCode>}
          footer={<Button onClick={() => setTool(null)}>{t('common.close')}</Button>}
        >
          <AppPasswords userId={tool.user.id} />
        </Drawer>
      )}
      {tool?.kind === 'sharing' && (
        <MailSharing userId={tool.user.id} mailbox={tool.user.login} onClose={() => setTool(null)} />
      )}
      {tool?.kind === 'import' && (
        <MailImport userId={tool.user.id} mailbox={tool.user.login} onClose={() => setTool(null)} />
      )}

      {/* Delete Confirmation */}
      <ConfirmDialog
        reversible={false}
        open={Boolean(deleteTarget)}
        onOpenChange={(open) => {
          if (!open) setDeleteTarget(null)
        }}
        title={t('xpanelEmail.emailAccounts.deleteEmailAccount')}
        description={t('xpanelEmail.emailAccounts.mailboxAllMessagesServerDeleted')}
        targetLabel={deleteTarget?.login ?? ''}
        destructive
        confirmLabel={t('common.delete')}
        onConfirm={async () => {
          if (!deleteTarget) return
          await apiDelete(`/api/service-users/${encodeURIComponent(deleteTarget.id)}`)
          pushToast({
            title: t('xpanelEmail.emailAccounts.mailboxDeleted'),
            description: deleteTarget.login,
            tone: 'ok',
          })
          await loadData()
        }}
      />
    </EmailPageShell>
  )
}
