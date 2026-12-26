import { Pencil, Plus, Trash2 } from 'lucide-react'
import { useMemo, useState } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Form } from '../../../components/Form.tsx'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { DataTable, type DataTableColumn, type RowAction } from '../../../components/DataTable.tsx'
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
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import {
  buildBreadcrumbs,
  extractErrorMessage,
  formatMibLimit,
  type AccountHomePayload,
  type DomainInfo,
  type ServiceUserInfo,
  type WorkspacePageProps,
} from './shared.tsx'
import { FolderPathField, ftpFolderHint } from '../files/FolderPathField.tsx'
import './messages.ts'

interface ServiceUsersResponse {
  readonly serviceUsers: readonly ServiceUserInfo[]
  readonly ftpFolderFollowsLinks: boolean | null
}

export function UserManagerPage({ surface, section, page }: WorkspacePageProps) {
  const { locale, t, tPage, tSection } = useI18n()
  const { pushToast } = useToast()

  const { data, loading, error: loadError, reload: loadUsers } = useLiveResource(async (signal) => {
    const [usersRes, homeRes] = await Promise.all([
      apiGet<ServiceUsersResponse>('/api/service-users', { signal }),
      apiGet<AccountHomePayload>('/api/account/home', { signal }),
    ])
    return { users: usersRes.serviceUsers, followsLinks: usersRes.ftpFolderFollowsLinks, domains: homeRes.domains }
  })
  const users = useMemo<readonly ServiceUserInfo[]>(() => data?.users ?? [], [data])
  const domains = useMemo<readonly DomainInfo[]>(() => data?.domains ?? [], [data])
  const error = loadError ? extractErrorMessage(loadError, locale) : null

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
      setFormError(translate(locale, 'xpanelGeneral.userManager.enableLeastOneServiceEmail'))
      return
    }
    const parsedQuota = Number.parseInt(mailboxQuotaMb, 10)
    if (svcEmail && (!Number.isFinite(parsedQuota) || parsedQuota < 1)) {
      setFormError(translate(locale, 'xpanelGeneral.userManager.mailboxQuotaMustPositiveNumber'))
      return
    }

    if (!editingUser) {
      if (!localPart.trim()) {
        setFormError(translate(locale, 'xpanelGeneral.common.usernameRequired'))
        return
      }
      if (!domainId) {
        setFormError(translate(locale, 'xpanelGeneral.userManager.selectDomain'))
        return
      }
      if (!password) {
        setFormError(translate(locale, 'xpanelGeneral.userManager.passwordRequiredNewUser'))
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
      // A field is sent only with its service, so a member whose roles cover one service can save it.
      const serviceFields = {
        ...(svcEmail ? { mailboxQuotaMb: parsedQuota } : {}),
        ...(svcFtp || svcWebdisk ? { ftpDir: ftpDir.trim() || 'public_html', webdiskReadOnly } : {}),
      }
      if (editingUser) {
        await apiPatch(`/api/service-users/${encodeURIComponent(editingUser.id)}`, {
          services: payloadServices,
          ...serviceFields,
          ...(password ? { password } : {}),
        })
        pushToast({
          title: translate(locale, 'xpanelGeneral.userManager.serviceUserUpdated'),
          description: editingUser.login,
          tone: 'ok',
        })
      } else {
        await apiPost('/api/service-users', {
          localPart: localPart.trim().toLowerCase(),
          domainId,
          password,
          services: payloadServices,
          ...serviceFields,
        })
        pushToast({
          title: translate(locale, 'xpanelGeneral.userManager.serviceUserCreated'),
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
      title: translate(locale, 'xpanelGeneral.userManager.serviceUserDeleted'),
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
        label: translate(locale, 'xpanelGeneral.userManager.totalServiceUsers'),
        value: formatNumber(users.length, locale),
      },
      {
        id: 'email',
        label: translate(locale, 'xpanelGeneral.userManager.emailEnabled'),
        value: formatNumber(emailCount, locale),
      },
      {
        id: 'ftp',
        label: translate(locale, 'xpanelGeneral.userManager.ftpEnabled'),
        value: formatNumber(ftpCount, locale),
      },
      {
        id: 'webdisk',
        label: translate(locale, 'xpanelGeneral.userManager.webDiskEnabled'),
        value: formatNumber(webdiskCount, locale),
      },
    ]
  }, [locale, users])

  const columns = useMemo<DataTableColumn<ServiceUserInfo>[]>(() => [
    {
      id: 'login',
      header: translate(locale, 'xpanelGeneral.userManager.login'),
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
      header: translate(locale, 'xpanelGeneral.userManager.services'),
      mobileRole: 'secondary',
      cell: row => (
        <div className="flex flex-wrap items-center gap-1.5">
          {row.services.email && <StatusBadge tone="info" label={translate(locale, 'xpanelGeneral.userManager.email')} />}
          {row.services.ftp && <StatusBadge tone="ok" label="FTP" />}
          {row.services.webdisk && (
            <StatusBadge
              tone="neutral"
              label={row.webdiskReadOnly ? translate(locale, 'xpanelGeneral.userManager.webDiskRo') : translate(locale, 'xpanelGeneral.userManager.webDisk')}
            />
          )}
        </div>
      ),
    },
    {
      id: 'quota',
      header: translate(locale, 'xpanelGeneral.userManager.quotaFolder'),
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
  ], [locale])

  const rowActions = useMemo<readonly RowAction<ServiceUserInfo>[]>(() => [
    {
      id: 'edit',
      action: row => (
        <Button
          variant="secondary"
          size="sm"
          leadingIcon={<Pencil className="size-3.5" aria-hidden="true" />}
          onClick={() => openEditDrawer(row)}
        >
          {t('common.edit')}
        </Button>
      ),
    },
    {
      id: 'delete',
      action: row => (
        <Button
          variant="danger"
          size="sm"
          iconOnly
          aria-label={`${t('common.delete')} ${row.login}`}
          onClick={() => setDeletingUser(row)}
        >
          <Trash2 className="size-3.5" aria-hidden="true" />
        </Button>
      ),
    },
  ], [t])

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={!loading && !error ? <LiveReadState state="verified" /> : error ? <LiveReadState state="unavailable" /> : undefined}
        primaryAction={{
          label: translate(locale, 'xpanelGeneral.userManager.addUser'),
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
          onRetry={loadUsers}
        />
      ) : (
        <>

          <DataTable
            rows={users}
            columns={columns}
            rowActions={rowActions}
            getRowId={row => row.id}
            getRowLabel={row => row.login}
            searchable
            searchPlaceholder={translate(locale, 'xpanelGeneral.userManager.searchServiceUsers')}
            searchMatcher={(row, q) => row.login.toLowerCase().includes(q) || row.ftpDir.toLowerCase().includes(q)}
            pageSize={25}
            emptyTitle={translate(locale, 'xpanelGeneral.userManager.noServiceUsersYet')}
            emptyDescription={translate(locale, 'xpanelGeneral.userManager.createServiceLoginEmailFtp')}
            emptyAction={
              <Button variant="primary" size="sm" onClick={openCreateDrawer} disabled={domains.length === 0}>
                {translate(locale, 'xpanelGeneral.userManager.addUser')}
              </Button>
            }
          />
          <StatStrip items={stats} />
        </>
      )}

      <Drawer
        open={drawerOpen}
        onOpenChange={(open) => {
          if (!formSaving) setDrawerOpen(open)
        }}
        title={editingUser ? translate(locale, 'xpanelGeneral.userManager.editServiceUser') : translate(locale, 'xpanelGeneral.userManager.addServiceUser')}
        description={
          editingUser
            ? editingUser.login
            : translate(locale, 'xpanelGeneral.userManager.oneLoginPasswordSharedAcross')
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
        <Form id="service-user-form" className="ds-form" onSubmit={(e) => { void handleSaveUser(e) }}>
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
              <Field label={translate(locale, 'xpanelGeneral.common.domain')} required>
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
            hint={editingUser ? translate(locale, 'xpanelGeneral.userManager.leaveEmptyKeepCurrentPassword') : undefined}
          >
            {({ id }) => (
              <Input
                id={id}
                type="password"
                value={password}
                onChange={e => setPassword(e.target.value)}
                disabled={formSaving}
                technicalLtr
                autoComplete="new-password"
                onGenerate={setPassword}
              />
            )}
          </Field>

          <div className="pt-2 border-t border-line space-y-2">
            <Switch
              checked={svcEmail}
              onCheckedChange={setSvcEmail}
              disabled={formSaving}
              label={translate(locale, 'xpanelGeneral.userManager.emailImapSmtpXmail')}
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
              label={translate(locale, 'xpanelGeneral.userManager.webDisk')}
            />
            {svcWebdisk && (
              <Switch
                checked={webdiskReadOnly}
                onCheckedChange={setWebdiskReadOnly}
                disabled={formSaving}
                label={translate(locale, 'xpanelGeneral.userManager.webDiskReadonly')}
              />
            )}
          </div>

          {svcEmail && (
            <Field label={translate(locale, 'xpanelGeneral.userManager.mailboxQuotaMib')}>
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
            <FolderPathField
              label={translate(locale, 'xpanelGeneral.userManager.homerelativeDirectory')}
              hint={svcFtp
                ? ftpFolderHint(locale, data?.followsLinks ?? null)
                : translate(locale, 'xpanelGeneral.userManager.examplePublicHtml')}
              value={ftpDir}
              onChange={setFtpDir}
              disabled={formSaving}
            />
          )}

          {formError && <ErrorState message={formError} />}
        </Form>
      </Drawer>

      <ConfirmDialog
        reversible={false}
        open={deletingUser !== null}
        onOpenChange={(open) => {
          if (!open) setDeletingUser(null)
        }}
        title={translate(locale, 'xpanelGeneral.userManager.deleteServiceUser')}
        description={translate(locale, 'xpanelGeneral.userManager.loginEveryServiceUsesEmail')}
        targetLabel={deletingUser?.login ?? ''}
        confirmLabel={t('common.delete')}
        destructive
        onConfirm={handleDeleteUser}
      />
    </div>
  )
}

export default UserManagerPage
