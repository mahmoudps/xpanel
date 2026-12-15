import { KeyRound, Pencil, Plus, Trash2 } from 'lucide-react'
import { useCallback, useEffect, useMemo, useState } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { DataTable, type DataTableColumn } from '../../../components/DataTable.tsx'
import { Drawer } from '../../../components/Drawer.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Field } from '../../../components/Field.tsx'
import { Input } from '../../../components/Input.tsx'
import { LiveReadState } from '../../../components/LiveReadState.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { Select } from '../../../components/Select.tsx'
import { Skeleton, TableSkeleton } from '../../../components/Skeleton.tsx'
import { StatStrip, type StatItem } from '../../../components/StatStrip.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { Switch } from '../../../components/Switch.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { apiDelete, apiGet, apiPatch, apiPost } from '../../../lib/api-client.ts'
import { formatNumber } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import {
  bi,
  buildBreadcrumbs,
  extractErrorMessage,
  formatMibLimit,
  type AccountHomePayload,
  type DomainInfo,
  type ServiceUserInfo,
  type WorkspacePageProps,
} from './shared.tsx'

interface ServiceUsersResponse {
  readonly serviceUsers: readonly ServiceUserInfo[]
}

function generateStrongPassword(): string {
  const upper = 'ABCDEFGHJKLMNPQRSTUVWXYZ'
  const lower = 'abcdefghijkmnopqrstuvwxyz'
  const digits = '23456789'
  const symbols = '!@#$%^&*-_'
  const all = upper + lower + digits + symbols
  const bytes = new Uint32Array(16)
  window.crypto.getRandomValues(bytes)
  const chars = [
    upper[bytes[0]! % upper.length]!,
    lower[bytes[1]! % lower.length]!,
    digits[bytes[2]! % digits.length]!,
    symbols[bytes[3]! % symbols.length]!,
  ]
  for (let i = 4; i < 16; i += 1) {
    chars.push(all[bytes[i]! % all.length]!)
  }
  return chars.join('')
}

export function UserManagerPage({ surface, section, page }: WorkspacePageProps) {
  const { locale, t, tPage, tSection } = useI18n()
  const { pushToast } = useToast()

  const [users, setUsers] = useState<readonly ServiceUserInfo[]>([])
  const [domains, setDomains] = useState<readonly DomainInfo[]>([])
  const [loading, setLoading] = useState(true)
  const [error, setError] = useState<{ message: string; unknownOutcome: boolean } | null>(null)

  const [drawerOpen, setDrawerOpen] = useState(false)
  const [editingUser, setEditingUser] = useState<ServiceUserInfo | null>(null)
  const [localPart, setLocalPart] = useState('')
  const [domainId, setDomainId] = useState('')
  const [password, setPassword] = useState('')
  const [svcEmail, setSvcEmail] = useState(true)
  const [svcFtp, setSvcFtp] = useState(false)
  const [svcWebdisk, setSvcWebdisk] = useState(false)
  const [webdiskReadOnly, setWebdiskReadOnly] = useState(false)
  const [mailboxQuotaMb, setMailboxQuotaMb] = useState('1024')
  const [ftpDir, setFtpDir] = useState('public_html')
  const [formSaving, setFormSaving] = useState(false)
  const [formError, setFormError] = useState<string | null>(null)

  const [deletingUser, setDeletingUser] = useState<ServiceUserInfo | null>(null)

  const pageTitle = tPage(surface, page.id, page.name)
  const sectionTitle = tSection(surface, section.id, section.name)
  const breadcrumbs = useMemo(
    () => buildBreadcrumbs(surface, sectionTitle, pageTitle, page.route),
    [surface, sectionTitle, pageTitle, page.route],
  )

  const loadUsers = useCallback(async (signal?: AbortSignal) => {
    setLoading(true)
    setError(null)
    try {
      const [usersRes, homeRes] = await Promise.all([
        apiGet<ServiceUsersResponse>('/api/service-users', { signal }),
        apiGet<AccountHomePayload>('/api/account/home', { signal }),
      ])
      if (signal?.aborted) return
      setUsers(usersRes.serviceUsers)
      setDomains(homeRes.domains)
      const primary = homeRes.domains.find(d => d.kind === 'primary') ?? homeRes.domains[0]
      if (primary) {
        setDomainId(prev => prev || primary.id)
      }
    } catch (err) {
      if (err instanceof DOMException && err.name === 'AbortError') return
      setError(extractErrorMessage(err, locale))
    } finally {
      if (!signal?.aborted) setLoading(false)
    }
  }, [locale])

  useEffect(() => {
    const controller = new AbortController()
    void loadUsers(controller.signal)
    return () => controller.abort()
  }, [loadUsers])

  const openCreateDrawer = () => {
    setEditingUser(null)
    setLocalPart('')
    const primary = domains.find(d => d.kind === 'primary') ?? domains[0]
    setDomainId(primary?.id ?? '')
    setPassword('')
    setSvcEmail(true)
    setSvcFtp(false)
    setSvcWebdisk(false)
    setWebdiskReadOnly(false)
    setMailboxQuotaMb('1024')
    setFtpDir('public_html')
    setFormError(null)
    setDrawerOpen(true)
  }

  const openEditDrawer = (user: ServiceUserInfo) => {
    setEditingUser(user)
    setPassword('')
    setSvcEmail(user.services.email)
    setSvcFtp(user.services.ftp)
    setSvcWebdisk(user.services.webdisk)
    setWebdiskReadOnly(user.webdiskReadOnly === true)
    setMailboxQuotaMb(user.mailboxQuotaMb === 'unlimited' ? '1024' : String(user.mailboxQuotaMb))
    setFtpDir(user.ftpDir || 'public_html')
    setFormError(null)
    setDrawerOpen(true)
  }

  const handleSaveUser = async (event: React.FormEvent) => {
    event.preventDefault()
    if (!svcEmail && !svcFtp && !svcWebdisk) {
      setFormError(bi(locale, 'Enable at least one service (Email, FTP, or Web Disk).', 'فعّل خدمة واحدة على الأقل (البريد أو FTP أو Web Disk).'))
      return
    }
    const parsedQuota = Number.parseInt(mailboxQuotaMb, 10)
    if (svcEmail && (!Number.isFinite(parsedQuota) || parsedQuota < 1)) {
      setFormError(bi(locale, 'Mailbox quota must be a positive number in MiB.', 'يجب أن تكون حصة صندوق البريد رقماً موجباً بالميجابايت.'))
      return
    }

    if (!editingUser) {
      if (!localPart.trim()) {
        setFormError(bi(locale, 'Username is required.', 'اسم المستخدم مطلوب.'))
        return
      }
      if (!domainId) {
        setFormError(bi(locale, 'Select a domain.', 'اختر النطاق.'))
        return
      }
      if (!password) {
        setFormError(bi(locale, 'Password is required for a new user.', 'كلمة المرور مطلوبة للمستخدم الجديد.'))
        return
      }
    }

    setFormSaving(true)
    setFormError(null)
    try {
      const payloadServices = {
        email: svcEmail,
        ftp: svcFtp,
        webdisk: svcWebdisk,
      }
      if (editingUser) {
        await apiPatch(`/api/service-users/${encodeURIComponent(editingUser.id)}`, {
          services: payloadServices,
          mailboxQuotaMb: svcEmail ? parsedQuota : editingUser.mailboxQuotaMb,
          ftpDir: ftpDir.trim() || 'public_html',
          webdiskReadOnly,
          ...(password ? { password } : {}),
        })
        pushToast({
          title: bi(locale, 'Service user updated', 'تم تحديث المستخدم'),
          description: editingUser.login,
          tone: 'ok',
        })
      } else {
        await apiPost('/api/service-users', {
          localPart: localPart.trim().toLowerCase(),
          domainId,
          password,
          services: payloadServices,
          mailboxQuotaMb: svcEmail ? parsedQuota : 1024,
          ftpDir: ftpDir.trim() || 'public_html',
          webdiskReadOnly,
        })
        pushToast({
          title: bi(locale, 'Service user created', 'تم إنشاء المستخدم'),
          tone: 'ok',
        })
      }
      setDrawerOpen(false)
      await loadUsers()
    } catch (err) {
      const parsed = extractErrorMessage(err, locale)
      setFormError(parsed.message)
      if (parsed.unknownOutcome) {
        pushToast({
          title: t('states.unknownOutcomeTitle'),
          description: parsed.message,
          tone: 'warn',
        })
      }
    } finally {
      setFormSaving(false)
    }
  }

  const handleDeleteUser = async () => {
    if (!deletingUser) return
    await apiDelete(`/api/service-users/${encodeURIComponent(deletingUser.id)}`)
    pushToast({
      title: bi(locale, 'Service user deleted', 'تم حذف المستخدم'),
      description: deletingUser.login,
      tone: 'ok',
    })
    await loadUsers()
  }

  const stats = useMemo<StatItem[]>(() => {
    const emailCount = users.filter(u => u.services.email).length
    const ftpCount = users.filter(u => u.services.ftp).length
    const webdiskCount = users.filter(u => u.services.webdisk).length
    return [
      {
        id: 'total',
        label: bi(locale, 'Total service users', 'إجمالي مستخدمي الخدمات'),
        value: formatNumber(users.length, locale),
      },
      {
        id: 'email',
        label: bi(locale, 'Email enabled', 'البريد مفعّل'),
        value: formatNumber(emailCount, locale),
      },
      {
        id: 'ftp',
        label: bi(locale, 'FTP enabled', 'FTP مفعّل'),
        value: formatNumber(ftpCount, locale),
      },
      {
        id: 'webdisk',
        label: bi(locale, 'Web Disk enabled', 'Web Disk مفعّل'),
        value: formatNumber(webdiskCount, locale),
      },
    ]
  }, [locale, users])

  const columns = useMemo<DataTableColumn<ServiceUserInfo>[]>(() => [
    {
      id: 'login',
      header: bi(locale, 'Login', 'اسم الدخول'),
      sortValue: row => row.login,
      mobileRole: 'primary',
      cell: row => (
        <span className="font-mono text-[14px] leading-[22px] font-semibold text-text">
          <Bdi>{row.login}</Bdi>
        </span>
      ),
    },
    {
      id: 'services',
      header: bi(locale, 'Services', 'الخدمات'),
      mobileRole: 'secondary',
      cell: row => (
        <div className="flex flex-wrap items-center gap-1.5">
          {row.services.email && <StatusBadge tone="info" label={bi(locale, 'Email', 'البريد')} />}
          {row.services.ftp && <StatusBadge tone="ok" label="FTP" />}
          {row.services.webdisk && (
            <StatusBadge
              tone="neutral"
              label={row.webdiskReadOnly ? bi(locale, 'Web Disk (RO)', 'Web Disk (قراءة)') : 'Web Disk'}
            />
          )}
        </div>
      ),
    },
    {
      id: 'quota',
      header: bi(locale, 'Quota / Folder', 'الحصة / المجلد'),
      mobileRole: 'metric',
      cell: row => (
        <div className="text-[13px] leading-[20px] text-text-2 space-y-0.5">
          {row.services.email && (
            <div className="tabular-nums">
              <Bdi>{formatMibLimit(row.mailboxQuotaMb, locale)}</Bdi>
            </div>
          )}
          {(row.services.ftp || row.services.webdisk) && (
            <div className="font-mono text-[12px] leading-[18px] text-muted">
              <Bdi>{row.ftpDir || 'public_html'}</Bdi>
            </div>
          )}
        </div>
      ),
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: row => (
        <div className="inline-flex items-center gap-2">
          <Button
            variant="secondary"
            size="sm"
            leadingIcon={<Pencil className="size-3.5" aria-hidden="true" />}
            onClick={() => openEditDrawer(row)}
          >
            {t('common.edit')}
          </Button>
          <Button
            variant="danger"
            size="sm"
            iconOnly
            aria-label={`${t('common.delete')} ${row.login}`}
            onClick={() => setDeletingUser(row)}
          >
            <Trash2 className="size-3.5" aria-hidden="true" />
          </Button>
        </div>
      ),
    },
  ], [locale, t])

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={!loading && !error ? <LiveReadState state="verified" /> : error ? <LiveReadState state="unavailable" /> : undefined}
        primaryAction={{
          label: bi(locale, 'Add user', 'إضافة مستخدم'),
          icon: <Plus className="size-4" aria-hidden="true" />,
          disabled: loading || domains.length === 0,
          onClick: openCreateDrawer,
        }}
      />

      {loading && users.length === 0 ? (
        <div className="space-y-6" aria-busy="true">
          <div className="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-4 gap-4">
            <Skeleton heightClass="h-28" />
            <Skeleton heightClass="h-28" />
            <Skeleton heightClass="h-28" />
            <Skeleton heightClass="h-28" />
          </div>
          <TableSkeleton rows={5} columns={4} />
        </div>
      ) : error && users.length === 0 ? (
        <ErrorState
          message={error.message}
          unknownOutcome={error.unknownOutcome}
          onRetry={() => { void loadUsers() }}
        />
      ) : (
        <>
          <StatStrip items={stats} />

          <DataTable
            rows={users}
            columns={columns}
            getRowId={row => row.id}
            getRowLabel={row => row.login}
            searchable
            searchPlaceholder={bi(locale, 'Search service users...', 'ابحث عن مستخدم...')}
            searchMatcher={(row, q) => row.login.toLowerCase().includes(q) || row.ftpDir.toLowerCase().includes(q)}
            pageSize={25}
            emptyTitle={bi(locale, 'No service users yet', 'لا يوجد مستخدمو خدمات بعد')}
            emptyDescription={bi(locale, 'Create a service login for Email, FTP, or Web Disk.', 'أنشئ حساب دخول لخدمات البريد أو FTP أو Web Disk.')}
            emptyAction={
              <Button variant="primary" size="sm" onClick={openCreateDrawer} disabled={domains.length === 0}>
                {bi(locale, 'Add user', 'إضافة مستخدم')}
              </Button>
            }
          />
        </>
      )}

      <Drawer
        open={drawerOpen}
        onOpenChange={(open) => {
          if (!formSaving) setDrawerOpen(open)
        }}
        title={editingUser ? bi(locale, 'Edit service user', 'تعديل مستخدم الخدمة') : bi(locale, 'Add service user', 'إضافة مستخدم خدمة')}
        description={
          editingUser
            ? editingUser.login
            : bi(locale, 'One login and password shared across selected services. Service users cannot sign in to xPanel.', 'اسم دخول وكلمة مرور واحدة للخدمات المحددة. لا يمكن لهذه الحسابات تسجيل الدخول إلى لوحة التحكم.')
        }
        footer={
          <>
            <Button variant="secondary" onClick={() => setDrawerOpen(false)} disabled={formSaving}>
              {t('common.cancel')}
            </Button>
            <Button
              type="submit"
              form="service-user-form"
              variant="primary"
              loading={formSaving}
              disabled={formSaving}
            >
              {editingUser ? t('common.save') : t('common.create')}
            </Button>
          </>
        }
      >
        <form id="service-user-form" className="ds-form" onSubmit={(e) => { void handleSaveUser(e) }} noValidate>
          {!editingUser ? (
            <>
              <Field label={t('auth.usernameLabel')} required>
                {({ id }) => (
                  <Input
                    id={id}
                    value={localPart}
                    onChange={e => setLocalPart(e.target.value)}
                    disabled={formSaving}
                    placeholder="user"
                    technicalLtr
                    autoComplete="off"
                    autoFocus
                  />
                )}
              </Field>
              <Field label={bi(locale, 'Domain', 'النطاق')} required>
                {({ id }) => (
                  <Select
                    id={id}
                    value={domainId}
                    onValueChange={setDomainId}
                    disabled={formSaving}
                    options={domains.map(d => ({ value: d.id, label: d.name }))}
                  />
                )}
              </Field>
            </>
          ) : (
            <div className="rounded-control border border-line bg-subtle px-3 py-2 font-mono text-[14px] leading-[22px] text-text">
              <Bdi>{editingUser.login}</Bdi>
            </div>
          )}

          <Field
            label={t('auth.passwordLabel')}
            required={!editingUser}
            hint={editingUser ? bi(locale, 'Leave empty to keep the current password.', 'اتركه فارغاً للإبقاء على كلمة المرور الحالية.') : undefined}
          >
            {({ id }) => (
              <div className="space-y-2">
                <Input
                  id={id}
                  type="password"
                  value={password}
                  onChange={e => setPassword(e.target.value)}
                  disabled={formSaving}
                  allowPasswordToggle
                  technicalLtr
                  autoComplete="new-password"
                />
                <Button
                  variant="ghost"
                  size="sm"
                  leadingIcon={<KeyRound className="size-3.5" aria-hidden="true" />}
                  onClick={() => setPassword(generateStrongPassword())}
                  disabled={formSaving}
                >
                  {bi(locale, 'Generate strong password', 'توليد كلمة مرور قوية')}
                </Button>
              </div>
            )}
          </Field>

          <div className="pt-2 border-t border-line space-y-2">
            <Switch
              checked={svcEmail}
              onCheckedChange={setSvcEmail}
              disabled={formSaving}
              label={bi(locale, 'Email (IMAP / SMTP / xMail)', 'البريد الإلكتروني (IMAP / SMTP / xMail)')}
            />
            <Switch
              checked={svcFtp}
              onCheckedChange={setSvcFtp}
              disabled={formSaving}
              label="FTP"
            />
            <Switch
              checked={svcWebdisk}
              onCheckedChange={setSvcWebdisk}
              disabled={formSaving}
              label="Web Disk"
            />
            {svcWebdisk && (
              <Switch
                checked={webdiskReadOnly}
                onCheckedChange={setWebdiskReadOnly}
                disabled={formSaving}
                label={bi(locale, 'Web Disk read-only', 'Web Disk للقراءة فقط')}
              />
            )}
          </div>

          {svcEmail && (
            <Field label={bi(locale, 'Mailbox quota (MiB)', 'حصة صندوق البريد (MiB)')}>
              {({ id }) => (
                <Input
                  id={id}
                  type="number"
                  min={1}
                  step={1}
                  value={mailboxQuotaMb}
                  onChange={e => setMailboxQuotaMb(e.target.value)}
                  disabled={formSaving}
                  technicalLtr
                />
              )}
            </Field>
          )}

          {(svcFtp || svcWebdisk) && (
            <Field
              label={bi(locale, 'Home-relative directory', 'المجلد النسبي في الحساب')}
              hint={bi(locale, 'Example: public_html', 'مثال: public_html')}
            >
              {({ id }) => (
                <Input
                  id={id}
                  value={ftpDir}
                  onChange={e => setFtpDir(e.target.value)}
                  disabled={formSaving}
                  technicalLtr
                  autoComplete="off"
                />
              )}
            </Field>
          )}

          {formError && <ErrorState message={formError} />}
        </form>
      </Drawer>

      <ConfirmDialog
        open={deletingUser !== null}
        onOpenChange={(open) => {
          if (!open) setDeletingUser(null)
        }}
        title={bi(locale, 'Delete service user', 'حذف مستخدم الخدمة')}
        description={bi(
          locale,
          'This removes the service user login and its active service configuration. Type the full login to confirm.',
          'سيؤدي هذا إلى حذف حساب الخدمة وإزالة صلاحياته. اكتب اسم الدخول كاملاً للتأكيد.',
        )}
        targetLabel={deletingUser?.login}
        requireTypedTarget
        confirmLabel={t('common.delete')}
        destructive
        onConfirm={handleDeleteUser}
      />
    </div>
  )
}

export default UserManagerPage
