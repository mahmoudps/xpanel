import { Download, Globe, HardDrive, Lock, Pencil, Plus, RefreshCw, Trash2 } from 'lucide-react'
import { useCallback, useMemo, useState } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Card, CardBody, CardHeader } from '../../../components/Card.tsx'
import { Columns } from '../../../components/Columns.tsx'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { DataTable, type DataTableColumn, type RowAction } from '../../../components/DataTable.tsx'
import { Drawer } from '../../../components/Drawer.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Field } from '../../../components/Field.tsx'
import { Input } from '../../../components/Input.tsx'
import { LiveReadState } from '../../../components/LiveReadState.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { ScrollRegion } from '../../../components/ScrollRegion.tsx'
import { Select } from '../../../components/Select.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { Switch } from '../../../components/Switch.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { apiDelete, apiGet, apiPatch, apiPost } from '../../../lib/api-client.ts'
import { downloadTextFile } from '../../../lib/download.ts'
import { useAuth } from '../../../lib/auth-context.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import {
  CopyValueButton,
  FactRow,
  FilesLoadError,
  FilesTableLoading,
  formatApiError,
  useFilePageMeta,
  type WorkspacePageProps,
} from './shared.tsx'
import { FolderPathField } from './FolderPathField.tsx'
import { translate } from '../../../lib/i18n.tsx'
import './messages.ts'

interface WebDiskAddress {
  readonly domain: string
  readonly url: string
}

interface WebDiskLogin {
  readonly kind: 'main' | 'user'
  readonly id: string | null
  readonly login: string
  readonly directory: string
  readonly access: 'read-write' | 'read-only'
  readonly otherServices: readonly ('email' | 'ftp')[]
}

interface WebDiskView {
  readonly context: { readonly accountId: string; readonly username: string }
  readonly port: number
  readonly addresses: readonly WebDiskAddress[]
  readonly unsecuredDomains: readonly string[]
  readonly logins: readonly WebDiskLogin[]
  readonly authentication: 'basic-over-tls'
}

interface DavConfigView {
  readonly principals: readonly {
    readonly kind: 'main' | 'mailbox'
    readonly login: string
    readonly profile: string | null
  }[]
}

const LOCAL_PART_RE = /^[a-z0-9][a-z0-9._+-]{0,63}$/
const DIRECTORY_RE = /^[^\s/][^\s]{0,239}$/

function buildWindowsWebDavScript(url: string, login: string): string {
  const safeHost = url.replace(/\/+$/, '')
  return [
    `' Web Disk (WebDAV over HTTPS) connection script`,
    `' Account: ${login}`,
    `Option Explicit`,
    `Dim net, drive, endpoint`,
    `Set net = CreateObject("WScript.Network")`,
    `endpoint = "${safeHost}"`,
    `drive = "Z:"`,
    `net.MapNetworkDrive drive, endpoint, False, "${login}"`,
    `MsgBox "Connected " & drive & " to " & endpoint, 64, "xPanel Web Disk"`,
  ].join('\r\n') + '\r\n'
}

function buildAppleWebDavProfile(domain: string, port: number, login: string): string {
  const safeId = login.replace(/[^A-Za-z0-9.-]/g, '_')
  return [
    '<?xml version="1.0" encoding="UTF-8"?>',
    '<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">',
    '<plist version="1.0">',
    '<dict>',
    '  <key>PayloadContent</key>',
    '  <array>',
    '    <dict>',
    '      <key>PayloadDescription</key>',
    `      <string>Web Disk (${domain}:${port})</string>`,
    '      <key>PayloadDisplayName</key>',
    `      <string>Web Disk (${login})</string>`,
    '      <key>PayloadIdentifier</key>',
    `      <string>co.xpanel.webdisk.${safeId}</string>`,
    '      <key>PayloadType</key>',
    '      <string>com.apple.webdav.account</string>',
    '      <key>PayloadUUID</key>',
    `      <string>webdisk-${safeId}</string>`,
    '      <key>PayloadVersion</key>',
    '      <integer>1</integer>',
    '      <key>Host</key>',
    `      <string>${domain}</string>`,
    '      <key>Port</key>',
    `      <integer>${port}</integer>`,
    '      <key>UseSSL</key>',
    '      <true/>',
    '      <key>UserName</key>',
    `      <string>${login}</string>`,
    '    </dict>',
    '  </array>',
    '  <key>PayloadDisplayName</key>',
    `  <string>xPanel Web Disk (${login})</string>`,
    '  <key>PayloadIdentifier</key>',
    `  <string>co.xpanel.profile.webdisk.${safeId}</string>`,
    '  <key>PayloadType</key>',
    '  <string>Configuration</string>',
    '  <key>PayloadUUID</key>',
    `  <string>profile-${safeId}</string>`,
    '  <key>PayloadVersion</key>',
    '  <integer>1</integer>',
    '</dict>',
    '</plist>',
  ].join('\n') + '\n'
}

/** So many addresses stand in full beside the client scripts; a longer list scrolls inside its card. */
const ADDRESSES_IN_VIEW = 5

export function WebDiskPage(props: WorkspacePageProps) {
  const { locale, t, pageTitle, capabilityState, breadcrumbs } = useFilePageMeta(props)
  const { pushToast } = useToast()
  const member = useAuth().principal?.kind === 'team'

  const { data, loading, error: rawLoadError, reload: loadWebDisk } = useLiveResource(async (signal) => {
    const [webDisk, dav] = await Promise.all([
      apiGet<WebDiskView>('/api/account/web-disk', { signal }),
      // Optional: without it the page only leaves out the calendar profile download link.
      // It is the owner's own, so a team member is not asked.
      member ? null : apiGet<DavConfigView>('/api/account/calendars-contacts/connection', { silentAuth: true, signal }).catch(() => null),
    ])
    return { view: webDisk, davProfileUrl: dav?.principals.find(p => p.kind === 'main')?.profile ?? null }
  }, { topics: ['state', 'job'], deps: [member] })
  const view = data?.view ?? null
  const davProfileUrl = data?.davProfileUrl ?? null
  const loadError = useMemo(
    () => (rawLoadError ? formatApiError(rawLoadError, locale) : null),
    [rawLoadError, locale],
  )

  // Create / Edit Drawer
  const [formOpen, setFormOpen] = useState(false)
  const [editingLogin, setEditingLogin] = useState<WebDiskLogin | null>(null)
  const [localPart, setLocalPart] = useState('')
  const [domainName, setDomainName] = useState('')
  const [password, setPassword] = useState('')
  const [directory, setDirectory] = useState('public_html')
  const [readOnly, setReadOnly] = useState(false)
  const [formBusy, setFormBusy] = useState(false)
  const [formError, setFormError] = useState<string | null>(null)

  // Client Setup Drawer
  const [setupLogin, setSetupLogin] = useState<WebDiskLogin | null>(null)

  // Delete Confirmation
  const [deleteTarget, setDeleteTarget] = useState<WebDiskLogin | null>(null)

  const domainOptions = useMemo(() => {
    if (!view) return []
    const names = [...view.addresses.map(a => a.domain), ...view.unsecuredDomains]
    return Array.from(new Set(names)).map(name => ({ value: name, label: name }))
  }, [view])

  const openCreateDrawer = useCallback(() => {
    setEditingLogin(null)
    setLocalPart('')
    setDomainName(view?.addresses[0]?.domain ?? view?.unsecuredDomains[0] ?? '')
    setPassword('')
    setDirectory('public_html')
    setReadOnly(false)
    setFormError(null)
    setFormOpen(true)
  }, [view])

  const openEditDrawer = useCallback((row: WebDiskLogin) => {
    setEditingLogin(row)
    const atIdx = row.login.indexOf('@')
    setLocalPart(atIdx > 0 ? row.login.slice(0, atIdx) : row.login)
    setDomainName(atIdx > 0 ? row.login.slice(atIdx + 1) : '')
    setPassword('')
    setDirectory(row.directory || 'public_html')
    setReadOnly(row.access === 'read-only')
    setFormError(null)
    setFormOpen(true)
  }, [])

  const handleSaveForm = async () => {
    if (formBusy) return
    setFormError(null)
    const cleanDir = directory.trim()
    if (!DIRECTORY_RE.test(cleanDir)) {
      setFormError(translate(locale, 'xpanelFiles.common.enterValidAccountrelativeDirectoryWithout'))
      return
    }
    if (editingLogin) {
      if (password && password.length < 8) {
        setFormError(translate(locale, 'xpanelFiles.common.passwordMustLeast8Characters'))
        return
      }
      setFormBusy(true)
      try {
        await apiPatch(`/api/service-users/${encodeURIComponent(editingLogin.id ?? '')}`, {
          ftpDir: cleanDir,
          webdiskReadOnly: readOnly,
          ...(password ? { password } : {}),
        })
        setFormOpen(false)
        await loadWebDisk()
        pushToast({ title: translate(locale, 'xpanelFiles.webDisk.webDiskAccountUpdated'), description: editingLogin.login, tone: 'ok' })
      } catch (err) {
        setFormError(formatApiError(err, locale).message)
      } finally {
        setFormBusy(false)
      }
      return
    }

    const cleanLocal = localPart.trim().toLowerCase()
    if (!LOCAL_PART_RE.test(cleanLocal)) {
      setFormError(translate(locale, 'xpanelFiles.webDisk.enterValidUsernameLettersDigits'))
      return
    }
    if (!domainName) {
      setFormError(translate(locale, 'xpanelFiles.common.selectDomain'))
      return
    }
    if (password.length < 8) {
      setFormError(translate(locale, 'xpanelFiles.common.passwordMustLeast8Characters'))
      return
    }

    setFormBusy(true)
    try {
      const login = `${cleanLocal}@${domainName}`
      await apiPost('/api/service-users', {
        login,
        password,
        services: { email: false, ftp: false, webdisk: true },
        mailboxQuotaMb: 1,
        ftpDir: cleanDir,
        webdiskReadOnly: readOnly,
      })
      setFormOpen(false)
      await loadWebDisk()
      pushToast({ title: translate(locale, 'xpanelFiles.webDisk.webDiskAccountCreated'), description: login, tone: 'ok' })
    } catch (err) {
      setFormError(formatApiError(err, locale).message)
    } finally {
      setFormBusy(false)
    }
  }

  const handleConfirmDelete = async () => {
    if (!deleteTarget || !deleteTarget.id) return
    if (deleteTarget.otherServices.length > 0) {
      await apiPatch(`/api/service-users/${encodeURIComponent(deleteTarget.id)}`, {
        services: {
          email: deleteTarget.otherServices.includes('email'),
          ftp: deleteTarget.otherServices.includes('ftp'),
          webdisk: false,
        },
      })
    } else {
      await apiDelete(`/api/service-users/${encodeURIComponent(deleteTarget.id)}`)
    }
    await loadWebDisk()
    pushToast({
      title: translate(locale, 'xpanelFiles.webDisk.webDiskAccessRemoved'),
      description: deleteTarget.login,
      tone: 'ok',
    })
  }

  const primaryAddress = view?.addresses[0] ?? null
  const [addressQuery, setAddressQuery] = useState('')
  const addressWords = addressQuery.trim().toLowerCase()
  const shownAddresses = (view?.addresses ?? []).filter(({ domain, url }) => `${domain} ${url}`.toLowerCase().includes(addressWords))
  const addressRow = ({ domain, url }: WebDiskAddress) => (
    <FactRow
      key={domain}
      label={domain}
      value={<Bdi className="font-mono text-[13px]">{url}</Bdi>}
      actions={<CopyValueButton value={url} locale={locale} />}
    />
  )

  const columns = useMemo<DataTableColumn<WebDiskLogin>[]>(() => [
    {
      id: 'login',
      header: translate(locale, 'xpanelFiles.webDisk.login'),
      sortValue: row => row.login,
      mobileRole: 'primary',
      cell: row => (
        <div className="flex flex-wrap items-center gap-2">
          <Bdi className="font-mono text-[13px] leading-[20px] font-semibold text-text">{row.login}</Bdi>
          {row.kind === 'main' && <StatusBadge tone="info" label={translate(locale, 'xpanelFiles.webDisk.mainAccount')} />}
        </div>
      ),
    },
    {
      id: 'directory',
      header: translate(locale, 'xpanelFiles.common.directory'),
      sortValue: row => row.directory,
      mobileRole: 'secondary',
      cell: row => (
        <Bdi className="font-mono text-[13px] leading-[20px] text-text-2">
          {row.kind === 'main' ? '/' : (row.directory || '/')}
        </Bdi>
      ),
    },
    {
      id: 'access',
      header: translate(locale, 'xpanelFiles.webDisk.access'),
      sortValue: row => row.access,
      mobileRole: 'metric',
      cell: row => (
        <StatusBadge
          tone={row.access === 'read-only' ? 'warn' : 'ok'}
          label={row.access === 'read-only' ? translate(locale, 'xpanelFiles.webDisk.readonly') : translate(locale, 'xpanelFiles.webDisk.readWrite')}
        />
      ),
    },
  ], [locale, t])

  const rowActions = useMemo<readonly RowAction<WebDiskLogin>[]>(() => [
    {
      id: 'configure',
      action: row => (
        <Button variant="secondary" size="sm" onClick={() => setSetupLogin(row)}>
          {translate(locale, 'xpanelFiles.webDisk.configureClient')}
        </Button>
      ),
    },
    {
      id: 'edit',
      action: row => row.kind === 'user' && (
        <Button
          variant="ghost"
          size="sm"
          aria-label={translate(locale, 'xpanelFiles.common.editLogin', { login: row.login })}
          onClick={() => openEditDrawer(row)}
        >
          <Pencil className="size-3.5" />
        </Button>
      ),
    },
    {
      id: 'delete',
      action: row => row.kind === 'user' && (
        <Button
          variant="ghost"
          size="sm"
          className="text-bad hover:bg-bad-soft"
          aria-label={translate(locale, 'xpanelFiles.webDisk.removeLogin', { login: row.login })}
          onClick={() => setDeleteTarget(row)}
        >
          <Trash2 className="size-3.5" />
        </Button>
      ),
    },
  ], [locale, openEditDrawer])

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state={capabilityState} />}
        primaryAction={{
          label: translate(locale, 'xpanelFiles.webDisk.createWebDiskAccount'),
          icon: <Plus className="size-4" />,
          disabled: domainOptions.length === 0,
          onClick: openCreateDrawer,
        }}
        secondaryActions={[
          {
            id: 'download-settings',
            label: translate(locale, 'xpanelFiles.webDisk.downloadConnectionSettings'),
            icon: <Download className="size-4" />,
            disabled: !view || view.addresses.length === 0,
            onSelect: () => {
              if (!view) return
              const content = [
                'Web Disk Connection Details (HTTPS / WebDAV)',
                '',
                ...view.addresses.map(a => `${a.domain}: ${a.url}`),
                '',
                ...view.logins.map(l => `${l.login} (${l.access}) -> ${l.directory || '/'}`),
              ].join('\n') + '\n'
              downloadTextFile(content, 'web-disk-settings.txt')
            },
          },
          {
            id: 'refresh',
            label: t('common.refresh'),
            icon: <RefreshCw className="size-4" />,
            onSelect: () => {
              void loadWebDisk()
            },
          },
        ]}
      />

      {loading ? (
        <FilesTableLoading rows={4} columns={4} />
      ) : loadError ? (
        <FilesLoadError error={loadError} onRetry={loadWebDisk} />
      ) : (
        <>
          <DataTable
            rows={view?.logins ?? []}
            columns={columns}
            rowActions={rowActions}
            getRowId={row => row.id ?? `main-${row.login}`}
            getRowLabel={row => row.login}
            searchable
            searchPlaceholder={translate(locale, 'xpanelFiles.webDisk.searchWebDiskAccounts')}
            searchMatcher={(row, q) => row.login.toLowerCase().includes(q) || row.directory.toLowerCase().includes(q)}
            pageSize={25}
            toolbarExtra={
              view ? (
                <span className="text-[12px] leading-[18px] text-muted tabular-nums">
                  {translate(locale, 'xpanelFiles.webDisk.portPortHttps', { port: String(view.port) })}
                </span>
              ) : undefined
            }
          />

          {view && (
            <Columns split="7:5">
              <Card>
                <CardHeader
                  title={translate(locale, 'xpanelFiles.webDisk.webdavEndpointsTlsConnection')}
                  subtitle={translate(locale, 'xpanelFiles.webDisk.connectOperatingSystemFileBrowser')}
                />
                <CardBody className="space-y-1">
                  <FactRow
                    label={translate(locale, 'xpanelFiles.webDisk.serverPortAuthentication')}
                    value={
                      <span className="inline-flex flex-wrap items-center gap-2">
                        <StatusBadge tone="ok" label={translate(locale, 'xpanelFiles.webDisk.basicOverTlsHttps')} icon={<Lock className="size-3.5" />} />
                        <Bdi className="font-mono text-[13px]">{`:${String(view.port)}`}</Bdi>
                      </span>
                    }
                  />
                  {view.addresses.length === 0 ? (
                    <FactRow
                      label={translate(locale, 'xpanelFiles.webDisk.servedWebdavEndpoints')}
                      value={
                        <span className="text-warn text-[13px]">
                          {translate(locale, 'xpanelFiles.webDisk.noDomainHasActiveSsl')}
                        </span>
                      }
                    />
                  ) : view.addresses.length > ADDRESSES_IN_VIEW ? (
                    <div className="border-b border-line pt-2">
                      <ScrollRegion
                        label={translate(locale, 'xpanelFiles.webDisk.servedWebdavEndpoints')}
                        count={shownAddresses.length}
                        query={addressQuery}
                        onQuery={setAddressQuery}
                      >
                        <div className="space-y-1">{shownAddresses.map(addressRow)}</div>
                      </ScrollRegion>
                    </div>
                  ) : (
                    view.addresses.map(addressRow)
                  )}
                  {view.unsecuredDomains.length > 0 && (
                    <FactRow
                      label={translate(locale, 'xpanelFiles.webDisk.domainsWithoutSslCertificateNot')}
                      value={<Bdi className="font-mono text-[12px] text-muted">{view.unsecuredDomains.join(', ')}</Bdi>}
                    />
                  )}
                </CardBody>
              </Card>

              <Card>
                <CardHeader
                  title={translate(locale, 'xpanelFiles.webDisk.quickClientScriptsProfiles')}
                  subtitle={translate(locale, 'xpanelFiles.webDisk.downloadOsConnectionHelpersPrimary')}
                />
                <CardBody className="space-y-3">
                  <div className="flex flex-wrap gap-2">
                    <Button
                      variant="secondary"
                      size="sm"
                      leadingIcon={<Download className="size-3.5" />}
                      disabled={!primaryAddress}
                      onClick={() => {
                        if (!primaryAddress || !view.logins[0]) return
                        downloadTextFile(
                          buildWindowsWebDavScript(primaryAddress.url, view.logins[0].login),
                          `${view.context.username}-web-disk.vbs`,
                        )
                      }}
                    >
                      {translate(locale, 'xpanelFiles.webDisk.windowsVbs')}
                    </Button>
                    <Button
                      variant="secondary"
                      size="sm"
                      leadingIcon={<Download className="size-3.5" />}
                      disabled={!primaryAddress}
                      onClick={() => {
                        if (!primaryAddress || !view.logins[0]) return
                        downloadTextFile(
                          buildAppleWebDavProfile(primaryAddress.domain, view.port, view.logins[0].login),
                          `${view.context.username}-web-disk.mobileconfig`,
                          'application/x-apple-aspen-config',
                        )
                      }}
                    >
                      {translate(locale, 'xpanelFiles.webDisk.appleMobileconfig')}
                    </Button>
                    {davProfileUrl && (
                      <a
                        href={davProfileUrl}
                        download="calendars-contacts.mobileconfig"
                        className="ds-btn ds-btn--ghost ds-btn--sm"
                      >
                        <Globe className="size-3.5" aria-hidden="true" />
                        <span>{translate(locale, 'xpanelFiles.webDisk.caldavCarddavMobileconfig')}</span>
                      </a>
                    )}
                  </div>
                  <div className="rounded-control bg-subtle border border-line p-3 text-[13px] leading-[20px] text-text-2 space-y-1.5">
                    <div className="font-semibold text-text flex items-center gap-1.5">
                      <HardDrive className="size-4 text-accent" aria-hidden="true" />
                      <span>{translate(locale, 'xpanelFiles.webDisk.desktopConnectionSteps')}</span>
                    </div>
                    <p>
                      {translate(locale, 'xpanelFiles.webDisk.macosFinderGoConnectServer')}
                    </p>
                    <p>
                      {translate(locale, 'xpanelFiles.webDisk.windowsRunDownloadedVbsScript')}
                    </p>
                  </div>
                </CardBody>
              </Card>
            </Columns>
          )}
        </>
      )}

      {/* Create / Edit Web Disk Account Drawer */}
      <Drawer
        open={formOpen}
        onOpenChange={(open) => {
          if (!formBusy) setFormOpen(open)
        }}
        title={
          editingLogin
            ? translate(locale, 'xpanelFiles.common.editLogin', { login: editingLogin.login })
            : translate(locale, 'xpanelFiles.webDisk.createWebDiskAccount')
        }
        description={translate(locale, 'xpanelFiles.webDisk.webDiskAccountsShareDirectory')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setFormOpen(false)} disabled={formBusy}>
              {t('common.cancel')}
            </Button>
            <Button variant="primary" loading={formBusy} onClick={() => { void handleSaveForm() }}>
              {editingLogin ? t('common.save') : t('common.create')}
            </Button>
          </>
        }
      >
        <div className="ds-form">
          {!editingLogin && (
            <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
              <Field label={translate(locale, 'xpanelFiles.common.username')} required>
                {({ id }) => (
                  <Input
                    id={id}
                    value={localPart}
                    onChange={e => setLocalPart(e.target.value)}
                    placeholder="storage"
                    technicalLtr
                  />
                )}
              </Field>
              <Field label={translate(locale, 'xpanelFiles.common.domain')} required>
                {({ id }) => (
                  <Select
                    id={id}
                    value={domainName}
                    onValueChange={setDomainName}
                    options={domainOptions}
                  />
                )}
              </Field>
            </div>
          )}

          <Field
            label={
              editingLogin
                ? translate(locale, 'xpanelFiles.common.newPasswordOptional')
                : translate(locale, 'xpanelFiles.common.password')
            }
            required={!editingLogin}
            hint={
              editingLogin
                ? translate(locale, 'xpanelFiles.webDisk.leaveEmptyKeepCurrentPassword')
                : translate(locale, 'xpanelFiles.common.minimum8Characters')
            }
          >
            {({ id, describedBy }) => (
              <Input
                id={id}
                type="password"
                value={password}
                onChange={e => setPassword(e.target.value)}
                aria-describedby={describedBy}
                technicalLtr
                onGenerate={setPassword}
              />
            )}
          </Field>

          <FolderPathField
            label={translate(locale, 'xpanelFiles.common.homeDirectory')}
            required
            hint={translate(locale, 'xpanelFiles.common.relativeAccountHome')}
            value={directory}
            onChange={setDirectory}
          />

          <Switch
            checked={readOnly}
            onCheckedChange={setReadOnly}
            label={translate(locale, 'xpanelFiles.webDisk.readonlyAccess')}
            description={translate(locale, 'xpanelFiles.webDisk.preventsUploadingModifyingDeletingFiles')}
          />

          {formError && <ErrorState message={formError} />}
        </div>
      </Drawer>

      {/* Client Setup Drawer for Specific Login */}
      <Drawer
        open={setupLogin !== null}
        onOpenChange={(open) => {
          if (!open) setSetupLogin(null)
        }}
        title={setupLogin ? setupLogin.login : ''}
        description={translate(locale, 'xpanelFiles.webDisk.webdavConnectionDetailsDownloadableScripts')}
        footer={
          <Button variant="primary" onClick={() => setSetupLogin(null)}>
            {t('common.close')}
          </Button>
        }
      >
        {setupLogin && view && (
          <div className="space-y-4">
            <FactRow
              label={translate(locale, 'xpanelFiles.webDisk.serverUrl')}
              value={<Bdi className="font-mono">{primaryAddress?.url ?? '—'}</Bdi>}
              actions={primaryAddress ? <CopyValueButton value={primaryAddress.url} locale={locale} /> : undefined}
            />
            <FactRow
              label={translate(locale, 'xpanelFiles.common.username')}
              value={<Bdi className="font-mono">{setupLogin.login}</Bdi>}
              actions={<CopyValueButton value={setupLogin.login} locale={locale} />}
            />
            <FactRow
              label={translate(locale, 'xpanelFiles.common.directory')}
              value={<Bdi className="font-mono">{setupLogin.kind === 'main' ? '/' : (setupLogin.directory || '/')}</Bdi>}
            />
            <FactRow
              label={translate(locale, 'xpanelFiles.webDisk.portTls')}
              value={<Bdi className="font-mono">{`${String(view.port)} (HTTPS)`}</Bdi>}
            />

            {primaryAddress && (
              <div className="pt-2 flex flex-wrap gap-2">
                <Button
                  variant="primary"
                  size="sm"
                  leadingIcon={<Download className="size-3.5" />}
                  onClick={() => downloadTextFile(
                    buildWindowsWebDavScript(primaryAddress.url, setupLogin.login),
                    `${setupLogin.login.replace(/[^a-z0-9._-]/gi, '_')}.vbs`,
                  )}
                >
                  {translate(locale, 'xpanelFiles.webDisk.downloadVbsScript')}
                </Button>
                <Button
                  variant="secondary"
                  size="sm"
                  leadingIcon={<Download className="size-3.5" />}
                  onClick={() => downloadTextFile(
                    buildAppleWebDavProfile(primaryAddress.domain, view.port, setupLogin.login),
                    `${setupLogin.login.replace(/[^a-z0-9._-]/gi, '_')}.mobileconfig`,
                    'application/x-apple-aspen-config',
                  )}
                >
                  {translate(locale, 'xpanelFiles.webDisk.downloadMobileconfig')}
                </Button>
              </div>
            )}
          </div>
        )}
      </Drawer>

      <ConfirmDialog
        reversible={false}
        open={deleteTarget !== null}
        onOpenChange={(open) => {
          if (!open) setDeleteTarget(null)
        }}
        title={translate(locale, 'xpanelFiles.webDisk.removeWebDiskAccount')}
        description={
          deleteTarget?.otherServices.length
            ? translate(locale, 'xpanelFiles.webDisk.loginNoLongerUseWeb')
            : translate(locale, 'xpanelFiles.webDisk.webDiskAccountDeletedLogin')
        }
        targetLabel={deleteTarget?.login ?? ''}
        confirmLabel={t('common.delete')}
        destructive
        onConfirm={handleConfirmDelete}
      />
    </div>
  )
}
