import {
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
  Trash2,
  Upload,
} from 'lucide-react'
import { useMemo, useState } from 'react'
import { ActionMenu } from '../../../components/ActionMenu.tsx'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Card } from '../../../components/Card.tsx'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { DataTable, type DataTableBulkAction, type DataTableColumn } from '../../../components/DataTable.tsx'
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
import { useLiveResource } from '../../../lib/live-resource.ts'
import { AddressImport } from './AddressImport.tsx'
import {
  CopyButton,
  EmailPageShell,
  extractDomainList,
  generateStrongPassword,
  getErrorDetail,
  launchXmailHandoff,
  LtrCode,
  QuotaBar,
  useEmailTx,
} from './shared.tsx'
import type { DomainItem, ServiceUserItem, WorkspacePageProps } from './types.ts'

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
  readonly certificate: string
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

interface DiskUsageResponse {
  readonly mailbox: string
  readonly totalBytes?: number
  readonly folders?: readonly DiskUsageFolder[]
}

export function EmailAccountsPage(props: WorkspacePageProps) {
  const { t, tPage } = useI18n()
  const { locale, tx } = useEmailTx()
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
  const error = useMemo(
    () => (loadError ? getErrorDetail(loadError, t('states.errorDefaultBody')) : null),
    [loadError, t],
  )
  const users = useMemo(() => data?.users ?? [], [data])
  const domains = useMemo<DomainItem[]>(() => data?.domains ?? [], [data])
  const [domainFilter, setDomainFilter] = useState<string>('all')
  const [statusFilter, setStatusFilter] = useState<string>('email')
  const [usageByLogin, setUsageByLogin] = useState<Record<string, number>>({})
  const [handoffBusyLogin, setHandoffBusyLogin] = useState<string | null>(null)
  const handedOff = Boolean(me?.impersonation)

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
        title: tx('Webmail opened in a new tab', 'تم فتح البريد الإلكتروني في تبويب جديد'),
        description: tx(
          'A one-time xMail handoff link was used.',
          'تم استخدام رابط دخول مؤقت لمرة واحدة إلى xMail.',
        ),
        tone: 'ok',
      })
    } else {
      pushToast({
        title: tx('Could not open Webmail', 'تعذر فتح البريد الإلكتروني'),
        description: result.message ?? tx(
          'Check that xMail is configured and the mailbox is active.',
          'تأكد من إعداد xMail وأن صندوق البريد نشط.',
        ),
        tone: 'bad',
      })
    }
  }

  const handleCreateMailbox = async (e: React.FormEvent) => {
    e.preventDefault()
    if (createPending) return
    const local = createLocalPart.trim().toLowerCase()
    if (!local || !createDomainId) {
      setCreateError(tx('Enter a mailbox name and choose a domain.', 'أدخل اسم البريد واختر النطاق.'))
      return
    }
    if (createPassword.length < 8) {
      setCreateError(tx('Password must be at least 8 characters.', 'يجب أن تتكون كلمة المرور من 8 أحرف على الأقل.'))
      return
    }
    const selectedDomainName = domains.find(d => d.id === createDomainId)?.name ?? ''
    if (!selectedDomainName) {
      setCreateError(tx('Choose a valid domain.', 'اختر نطاقاً صالحاً.'))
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
        title: tx('Mailbox created', 'تم إنشاء صندوق البريد'),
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
          title: tx('Quota updated', 'تم تحديث الحصة التخزينية'),
          description: editUser.login,
          tone: 'ok',
        })
      } else {
        if (editPassword.length < 8) {
          setEditError(tx('Password must be at least 8 characters.', 'يجب أن تتكون كلمة المرور من 8 أحرف على الأقل.'))
          setEditPending(false)
          return
        }
        await apiPatch(`/api/service-users/${encodeURIComponent(editUser.id)}`, {
          password: editPassword,
        })
        pushToast({
          title: tx('Mailbox password updated', 'تم تحديث كلمة مرور صندوق البريد'),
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
          ? tx('Mailbox resumed', 'تم استئناف صندوق البريد')
          : tx('Mailbox suspended', 'تم إيقاف صندوق البريد'),
        description: user.login,
        tone: 'ok',
      })
      await loadData()
    } catch (err) {
      pushToast({
        title: tx('Could not update mailbox state', 'تعذر تحديث حالة صندوق البريد'),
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
    if (!setupLogin || !sendToEmail.trim() || sendPending) return
    setSendPending(true)
    try {
      await apiPost('/api/account/email/connect-devices/send-instructions', {
        mailbox: setupLogin,
        email: sendToEmail.trim(),
      })
      pushToast({
        title: tx('Setup instructions sent', 'تم إرسال تعليمات الإعداد'),
        description: sendToEmail.trim(),
        tone: 'ok',
      })
      setSendToEmail('')
    } catch (err) {
      pushToast({
        title: tx('Could not send instructions', 'تعذر إرسال التعليمات'),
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
      if (typeof data.totalBytes === 'number') {
        setUsageByLogin(prev => ({ ...prev, [login]: data.totalBytes! / (1024 * 1024) }))
      }
    } catch (err) {
      setDiskError({
        message: getErrorDetail(err, tx('Disk usage requires an active host agent.', 'تتطلب قراءة استخدام القرص وكيل خادم متصل.')).message,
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
        title: tx('Mailbox cleanup completed', 'تم تنظيف صندوق البريد'),
        description: diskLogin,
        tone: 'ok',
      })
      await openDiskUsage(diskLogin)
    } catch (err) {
      setDiskError({ message: getErrorDetail(err, t('states.errorDefaultBody')).message, hostGated: false })
    } finally {
      setCleanupPending(false)
    }
  }

  const bulkActions = useMemo<DataTableBulkAction<ServiceUserItem>[]>(() => [
    {
      id: 'suspend',
      label: tx('Suspend email', 'تعليق البريد'),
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
      label: tx('Resume email', 'استئناف البريد'),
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
  ], [tx])

  const columns = useMemo<DataTableColumn<ServiceUserItem>[]>(() => [
    {
      id: 'login',
      header: tx('Mailbox', 'صندوق البريد'),
      sortValue: row => row.login,
      mobileRole: 'primary',
      cell: row => (
        <div className="min-w-0 space-y-1">
          <div className="font-medium text-text break-all">
            <LtrCode>{row.login}</LtrCode>
          </div>
          <div className="flex flex-wrap items-center gap-1.5">
            {row.services.email && <StatusBadge tone="info" label={tx('Email', 'البريد')} />}
            {row.services.ftp && <StatusBadge tone="neutral" label="FTP" />}
            {row.services.webdisk && <StatusBadge tone="neutral" label={tx('Web Disk', 'قرص الويب (Web Disk)')} />}
          </div>
        </div>
      ),
    },
    {
      id: 'quota',
      header: tx('Quota', 'الحصة التخزينية'),
      sortValue: row => (row.mailboxQuotaMb === 'unlimited' ? Number.MAX_SAFE_INTEGER : row.mailboxQuotaMb),
      mobileRole: 'metric',
      cell: row => (
        <QuotaBar
          usedMb={usageByLogin[row.login] ?? null}
          quotaMb={row.mailboxQuotaMb}
          label={tx(`Quota for ${row.login}`, `حصة ${row.login}`)}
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
          label={row.services.email ? tx('Active', 'نشط') : tx('Suspended', 'معلّق')}
        />
      ),
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: row => (
        <div className="flex flex-wrap items-center justify-end gap-2">
          <Button
            variant="secondary"
            size="sm"
            leadingIcon={<ExternalLink className="size-3.5" />}
            disabled={!row.services.email || handedOff}
            title={handedOff ? tx('Webmail opens only when the account owner signs in. A session opened from xWHM cannot open it.', 'يفتح البريد فقط عند دخول صاحب الحساب بنفسه، ولا يمكن فتحه من جلسة مفتوحة من xWHM.') : undefined}
            loading={handoffBusyLogin === row.login}
            onClick={() => {
              void handleOpenWebmail(row.login)
            }}
          >
            {tx('Open Webmail', 'فتح البريد')}
          </Button>
          {canConnectDevices && (
            <Button
              variant="ghost"
              size="sm"
              leadingIcon={<Settings2 className="size-3.5" />}
              disabled={!row.services.email}
              onClick={() => {
                void openClientSetup(row.login)
              }}
            >
              {tx('Devices', 'الأجهزة')}
            </Button>
          )}
          <ActionMenu
            items={[
              {
                id: 'quota',
                label: tx('Edit quota', 'تعديل الحصة'),
                icon: <SlidersHorizontal className="size-4" />,
                onSelect: () => openEditDrawer(row, 'quota'),
              },
              {
                id: 'password',
                label: tx('Change password', 'تغيير كلمة المرور'),
                icon: <KeyRound className="size-4" />,
                onSelect: () => openEditDrawer(row, 'password'),
              },
              {
                id: 'toggle',
                label: row.services.email ? tx('Suspend email', 'تعليق البريد') : tx('Resume email', 'استئناف البريد'),
                icon: row.services.email ? <PauseCircle className="size-4" /> : <PlayCircle className="size-4" />,
                onSelect: () => {
                  void handleToggleEmailService(row, !row.services.email)
                },
              },
              {
                id: 'disk',
                label: tx('Disk usage & cleanup', 'استخدام القرص والتنظيف'),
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
        </div>
      ),
    },
  ], [t, tx, usageByLogin, handoffBusyLogin, handedOff, canConnectDevices, canReadUsage])

  const domainOptions = useMemo(
    () => [
      { value: 'all', label: tx('All domains', 'جميع النطاقات') },
      ...domains.map(d => ({ value: d.name, label: d.name })),
    ],
    [domains, tx],
  )

  return (
    <EmailPageShell
      {...props}
      primaryAction={{
        label: tx('Create mailbox', 'إنشاء بريد'),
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
          label: tx('Import addresses', 'استيراد العناوين'),
          icon: <Upload className="size-4" />,
          disabled: domains.length === 0,
          onSelect: () => setImportOpen(true),
        },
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
          getRowId={row => row.id}
          getRowLabel={row => row.login}
          selectable
          bulkActions={bulkActions}
          searchable
          searchPlaceholder={tx('Search mailboxes...', 'ابحث عن صناديق البريد...')}
          searchMatcher={(row, q) => row.login.toLowerCase().includes(q)}
          scrollRegionLabel={tPage(props.surface, props.page.id, props.page.name)}
          emptyTitle={tx('No email accounts yet', 'لا توجد حسابات بريد بعد')}
          emptyDescription={tx(
            'Create your first mailbox to receive mail and access xMail.',
            'أنشئ أول صندوق بريد لاستقبال الرسائل والدخول إلى xMail.',
          )}
          emptyAction={
            <Button
              variant="primary"
              size="sm"
              leadingIcon={<Plus className="size-4" />}
              disabled={domains.length === 0}
              onClick={() => setCreateOpen(true)}
            >
              {tx('Create mailbox', 'إنشاء بريد')}
            </Button>
          }
          toolbarExtra={
            <div className="flex flex-wrap items-center gap-2">
              <Select
                ariaLabel={tx('Filter by domain', 'تصفية حسب النطاق')}
                value={domainFilter}
                onValueChange={setDomainFilter}
                options={domainOptions}
                className="min-w-[160px]"
              />
              <Select
                ariaLabel={tx('Filter by status', 'تصفية حسب الحالة')}
                value={statusFilter}
                onValueChange={setStatusFilter}
                options={[
                  { value: 'email', label: tx('Active email', 'بريد نشط') },
                  { value: 'paused', label: tx('Suspended / other', 'معلّق / أخرى') },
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
        title={tx('Create mailbox', 'إنشاء صندوق بريد')}
        description={tx(
          'Create an email address under one of your account domains.',
          'أنشئ عنوان بريد إلكتروني على أحد نطاقات حسابك.',
        )}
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
              {tx('Create mailbox', 'إنشاء صندوق البريد')}
            </Button>
          </>
        }
      >
        <form id="create-mailbox-form" className="ds-form" onSubmit={e => { void handleCreateMailbox(e) }}>
          <Field label={tx('Username', 'اسم المستخدم')} required>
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

          <Field label={tx('Domain', 'النطاق')} required>
            {({ id }) => (
              <Select
                id={id}
                value={createDomainId}
                onValueChange={setCreateDomainId}
                options={domains.map(d => ({ value: d.id, label: d.name }))}
                placeholder={tx('Select a domain', 'اختر نطاقاً')}
              />
            )}
          </Field>

          <Field
            label={tx('Password', 'كلمة المرور')}
            required
            hint={tx('Minimum 8 characters. Keep a strong unique password.', '8 أحرف على الأقل. استخدم كلمة مرور قوية وفريدة.')}
          >
            {({ id }) => (
              <div className="space-y-2">
                <Input
                  id={id}
                  type="password"
                  allowPasswordToggle
                  technicalLtr
                  value={createPassword}
                  onChange={e => setCreatePassword(e.target.value)}
                  autoComplete="new-password"
                  minLength={8}
                  required
                />
                <Button
                  variant="ghost"
                  size="sm"
                  onClick={() => setCreatePassword(generateStrongPassword())}
                >
                  {tx('Generate strong password', 'توليد كلمة مرور قوية')}
                </Button>
              </div>
            )}
          </Field>

          <Switch
            checked={createUnlimited}
            onCheckedChange={setCreateUnlimited}
            label={tx('Unlimited quota', 'حصة تخزين غير محدودة')}
            description={tx('Still bounded by overall account disk quota.', 'تظل مقيّدة بالمساحة الإجمالية للحساب.')}
          />

          {!createUnlimited && (
            <Field label={tx('Mailbox quota (MiB)', 'حصة صندوق البريد (MiB)')} required>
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
        </form>
      </Drawer>

      {/* Edit Quota / Password Drawer */}
      <Drawer
        open={Boolean(editUser)}
        onOpenChange={(open) => {
          if (!open) setEditUser(null)
        }}
        title={
          editMode === 'quota'
            ? tx('Edit mailbox quota', 'تعديل حصة صندوق البريد')
            : tx('Change mailbox password', 'تغيير كلمة مرور صندوق البريد')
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
        <form id="edit-mailbox-form" className="ds-form" onSubmit={e => { void handleSaveEdit(e) }}>
          {editMode === 'quota' ? (
            <>
              <Switch
                checked={editUnlimited}
                onCheckedChange={setEditUnlimited}
                label={tx('Unlimited quota', 'حصة غير محدودة')}
              />
              {!editUnlimited && (
                <Field label={tx('Mailbox quota (MiB)', 'الحصة التخزينية (MiB)')} required>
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
            <Field label={tx('New password', 'كلمة المرور الجديدة')} required>
              {({ id }) => (
                <div className="space-y-2">
                  <Input
                    id={id}
                    type="password"
                    allowPasswordToggle
                    technicalLtr
                    value={editPassword}
                    onChange={e => setEditPassword(e.target.value)}
                    minLength={8}
                    autoComplete="new-password"
                    required
                  />
                  <Button
                    variant="ghost"
                    size="sm"
                    onClick={() => setEditPassword(generateStrongPassword())}
                  >
                    {tx('Generate strong password', 'توليد كلمة مرور قوية')}
                  </Button>
                </div>
              )}
            </Field>
          )}
          {editError && <ErrorState message={editError} />}
        </form>
      </Drawer>

      {/* IMAP / SMTP Client Config Drawer */}
      <Drawer
        open={Boolean(setupLogin)}
        onOpenChange={(open) => {
          if (!open) setSetupLogin(null)
        }}
        title={tx('Mail client settings (IMAP / SMTP)', 'إعدادات تطبيقات البريد (IMAP / SMTP)')}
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
                <span className="text-[13px] text-muted">{tx('Username', 'اسم المستخدم')}</span>
                <div className="flex items-center gap-1">
                  <LtrCode>{setupData.username ?? setupLogin}</LtrCode>
                  <CopyButton value={setupData.username ?? setupLogin ?? ''} />
                </div>
              </div>
              <div className="flex items-center justify-between gap-2">
                <span className="text-[13px] text-muted">{tx('Mail server hostname', 'اسم مضيف الخادم')}</span>
                <div className="flex items-center gap-1">
                  <LtrCode>{setupData.hostname ?? tx('Not configured', 'غير مُعد')}</LtrCode>
                  {setupData.hostname && <CopyButton value={setupData.hostname} />}
                </div>
              </div>
              <div className="flex items-center justify-between gap-2">
                <span className="text-[13px] text-muted">{tx('Authentication', 'المصادقة')}</span>
                <span className="text-[13px] font-medium text-text">{tx('Normal password (TLS)', 'كلمة المرور (TLS)')}</span>
              </div>
            </Card>

            <div className="space-y-3">
              <h3 className="text-[16px] leading-[24px] font-semibold text-text">
                {tx('Incoming (IMAP)', 'البريد الوارد (IMAP)')}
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
                {tx('Outgoing (SMTP)', 'البريد الصادر (SMTP)')}
              </h3>
              <div className="space-y-2">
                {setupData.outgoing.map(ep => (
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

            {setupData.downloads.length > 0 && (
              <div className="space-y-2">
                <h3 className="text-[16px] leading-[24px] font-semibold text-text">
                  {tx('Configuration profiles', 'ملفات الإعداد التلقائي')}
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
                        ? tx('Apple Mail profile (.mobileconfig)', 'ملف Apple Mail (.mobileconfig)')
                        : tx('Thunderbird autoconfig (XML)', 'ملف Thunderbird (XML)')}
                    </a>
                  ))}
                </div>
              </div>
            )}

            <form className="ds-form pt-4 border-t border-line" onSubmit={e => { void handleSendInstructions(e) }}>
              <Field label={tx('Email instructions to', 'إرسال التعليمات إلى البريد')}>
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
                      {tx('Send', 'إرسال')}
                    </Button>
                  </div>
                )}
              </Field>
            </form>
          </div>
        ) : (
          <EmptyState title={tx('No client settings available', 'لا توجد إعدادات متاحة')} />
        )}
      </Drawer>

      {/* Disk Usage Drawer */}
      <Drawer
        open={Boolean(diskLogin)}
        onOpenChange={(open) => {
          if (!open) setDiskLogin(null)
        }}
        title={tx('Mailbox disk usage & cleanup', 'استخدام مساحة صندوق البريد')}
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
                <span className="text-[13px] text-text-2">{tx('Total used', 'إجمالي المساحة المستخدمة')}</span>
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
                      <LtrCode>{folder.name}</LtrCode>
                    </div>
                    <div className="flex items-center gap-4 tabular-nums text-text-2">
                      <span>{formatNumber(folder.messages, locale)} {tx('msgs', 'رسالة')}</span>
                      <span className="font-medium text-text"><Bdi>{formatBytes(folder.bytes, locale)}</Bdi></span>
                    </div>
                  </div>
                ))}
              </div>
            ) : (
              <EmptyState title={tx('No folders reported', 'لم يتم الإبلاغ عن مجلدات')} />
            )}

            <div className="pt-4 border-t border-line space-y-3">
              <Field label={tx('Cleanup preset', 'خيار التنظيف')}>
                {({ id }) => (
                  <Select
                    id={id}
                    value={cleanupPreset}
                    onValueChange={setCleanupPreset}
                    options={[
                      { value: 'trash_30d', label: tx('Purge Trash older than 30 days', 'حذف المهملات الأقدم من 30 يوماً') },
                      { value: 'spam_30d', label: tx('Purge Spam older than 30 days', 'حذف البريد المزعج الأقدم من 30 يوماً') },
                      { value: 'trash_all', label: tx('Empty Trash', 'إفراغ سلة المهملات') },
                      { value: 'spam_all', label: tx('Empty Spam folder', 'إفراغ مجلد البريد المزعج') },
                    ]}
                  />
                )}
              </Field>
              <Button variant="danger" size="sm" loading={cleanupPending} onClick={() => { void handleRunCleanup() }}>
                {tx('Run cleanup', 'تنفيذ التنظيف')}
              </Button>
            </div>
          </div>
        ) : null}
      </Drawer>

      <AddressImport open={importOpen} onOpenChange={setImportOpen} onImported={loadData} />

      {/* Delete Confirmation */}
      <ConfirmDialog
        open={Boolean(deleteTarget)}
        onOpenChange={(open) => {
          if (!open) setDeleteTarget(null)
        }}
        title={tx('Delete email account', 'حذف حساب البريد')}
        description={tx(
          'The mailbox and all its messages on this server are deleted, and its owner can no longer sign in. This cannot be undone.',
          'يُحذف صندوق البريد وجميع رسائله على هذا الخادم، ولن يتمكن صاحبه من الدخول. لا يمكن التراجع.',
        )}
        targetLabel={deleteTarget?.login}
        destructive
        confirmLabel={t('common.delete')}
        onConfirm={async () => {
          if (!deleteTarget) return
          await apiDelete(`/api/service-users/${encodeURIComponent(deleteTarget.id)}`)
          pushToast({
            title: tx('Mailbox deleted', 'تم حذف صندوق البريد'),
            description: deleteTarget.login,
            tone: 'ok',
          })
          await loadData()
        }}
      />
    </EmailPageShell>
  )
}
