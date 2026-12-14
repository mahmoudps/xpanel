import { Download, Globe, HardDrive, Lock, Pencil, Plus, RefreshCw, Trash2 } from 'lucide-react'
import { useCallback, useEffect, useMemo, useState } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Card, CardBody, CardHeader } from '../../../components/Card.tsx'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { DataTable, type DataTableColumn } from '../../../components/DataTable.tsx'
import { Drawer } from '../../../components/Drawer.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Field } from '../../../components/Field.tsx'
import { Input } from '../../../components/Input.tsx'
import { LiveReadState } from '../../../components/LiveReadState.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { Select } from '../../../components/Select.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { Switch } from '../../../components/Switch.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { apiDelete, apiGet, apiPatch, apiPost } from '../../../lib/api-client.ts'
import { formatNumber } from '../../../lib/formatters.ts'
import {
  bi,
  CopyValueButton,
  downloadTextFile,
  FactRow,
  FilesLoadError,
  FilesTableLoading,
  formatApiError,
  useFilePageMeta,
  type WorkspacePageProps,
} from './shared.tsx'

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

export function WebDiskPage(props: WorkspacePageProps) {
  const { locale, t, pageTitle, capabilityState, breadcrumbs } = useFilePageMeta(props)
  const { pushToast } = useToast()

  const [view, setView] = useState<WebDiskView | null>(null)
  const [davProfileUrl, setDavProfileUrl] = useState<string | null>(null)
  const [loading, setLoading] = useState(true)
  const [loadError, setLoadError] = useState<{ message: string; unknownOutcome: boolean } | null>(null)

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

  const loadWebDisk = useCallback(async () => {
    setLoading(true)
    setLoadError(null)
    try {
      const data = await apiGet<WebDiskView>('/api/account/web-disk')
      setView(data)
      if (!domainName) {
        const firstDomain = data.addresses[0]?.domain ?? data.unsecuredDomains[0] ?? ''
        if (firstDomain) setDomainName(firstDomain)
      }
      void apiGet<DavConfigView>('/api/account/calendars-contacts/connection', { silentAuth: true })
        .then((dav) => {
          const mainProfile = dav.principals.find(p => p.kind === 'main')?.profile ?? null
          setDavProfileUrl(mainProfile)
        })
        .catch(() => {
          setDavProfileUrl(null)
        })
    } catch (err) {
      setLoadError(formatApiError(err, locale))
    } finally {
      setLoading(false)
    }
  }, [domainName, locale])

  useEffect(() => {
    void loadWebDisk()
  }, [loadWebDisk])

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
      setFormError(bi(locale, 'Enter a valid account-relative directory without leading slashes or spaces.', 'أدخل مسار مجلد نسبي صالح بدون شرطة مائلة في البداية أو مسافات.'))
      return
    }
    if (editingLogin) {
      if (password && password.length < 8) {
        setFormError(bi(locale, 'Password must be at least 8 characters.', 'كلمة المرور يجب أن تكون 8 أحرف على الأقل.'))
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
        pushToast({ title: bi(locale, 'Web Disk account updated', 'تم تحديث حساب Web Disk'), description: editingLogin.login, tone: 'ok' })
      } catch (err) {
        setFormError(formatApiError(err, locale).message)
      } finally {
        setFormBusy(false)
      }
      return
    }

    const cleanLocal = localPart.trim().toLowerCase()
    if (!LOCAL_PART_RE.test(cleanLocal)) {
      setFormError(bi(locale, 'Enter a valid username (letters, digits, dot, dash, underscore).', 'أدخل اسم مستخدم صالحاً.'))
      return
    }
    if (!domainName) {
      setFormError(bi(locale, 'Select a domain.', 'اختر نطاقاً.'))
      return
    }
    if (password.length < 8) {
      setFormError(bi(locale, 'Password must be at least 8 characters.', 'كلمة المرور يجب أن تكون 8 أحرف على الأقل.'))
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
      pushToast({ title: bi(locale, 'Web Disk account created', 'تم إنشاء حساب Web Disk'), description: login, tone: 'ok' })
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
      title: bi(locale, 'Web Disk access removed', 'تمت إزالة صلاحية Web Disk'),
      description: deleteTarget.login,
      tone: 'ok',
    })
  }

  const primaryAddress = view?.addresses[0] ?? null

  const columns = useMemo<DataTableColumn<WebDiskLogin>[]>(() => [
    {
      id: 'login',
      header: bi(locale, 'Login', 'اسم الدخول'),
      sortValue: row => row.login,
      mobileRole: 'primary',
      cell: row => (
        <div className="flex flex-wrap items-center gap-2">
          <Bdi className="font-mono text-[13px] leading-[20px] font-semibold text-text">{row.login}</Bdi>
          {row.kind === 'main' && <StatusBadge tone="info" label={bi(locale, 'Main account', 'الحساب الرئيسي')} />}
        </div>
      ),
    },
    {
      id: 'directory',
      header: bi(locale, 'Directory', 'المجلد'),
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
      header: bi(locale, 'Access', 'الصلاحية'),
      sortValue: row => row.access,
      mobileRole: 'metric',
      cell: row => (
        <StatusBadge
          tone={row.access === 'read-only' ? 'warn' : 'ok'}
          label={row.access === 'read-only' ? bi(locale, 'Read-only', 'للقراءة فقط') : bi(locale, 'Read & write', 'قراءة وكتابة')}
        />
      ),
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: row => (
        <div className="inline-flex items-center justify-end gap-2">
          <Button
            variant="secondary"
            size="sm"
            onClick={() => setSetupLogin(row)}
          >
            {bi(locale, 'Configure client', 'إعداد العميل')}
          </Button>
          {row.kind === 'user' && (
            <>
              <Button
                variant="ghost"
                size="sm"
                aria-label={bi(locale, `Edit ${row.login}`, `تعديل ${row.login}`)}
                onClick={() => openEditDrawer(row)}
              >
                <Pencil className="size-3.5" />
              </Button>
              <Button
                variant="ghost"
                size="sm"
                className="text-bad hover:bg-bad-soft"
                aria-label={bi(locale, `Remove ${row.login}`, `إزالة ${row.login}`)}
                onClick={() => setDeleteTarget(row)}
              >
                <Trash2 className="size-3.5" />
              </Button>
            </>
          )}
        </div>
      ),
    },
  ], [locale, t, openEditDrawer])

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state={capabilityState} />}
        primaryAction={{
          label: bi(locale, 'Create Web Disk account', 'إنشاء حساب Web Disk'),
          icon: <Plus className="size-4" />,
          disabled: domainOptions.length === 0,
          onClick: openCreateDrawer,
        }}
        secondaryActions={[
          {
            id: 'download-settings',
            label: bi(locale, 'Download connection settings', 'تنزيل إعدادات الاتصال'),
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
        <FilesLoadError error={loadError} onRetry={() => { void loadWebDisk() }} />
      ) : (
        <>
          <DataTable
            rows={view?.logins ?? []}
            columns={columns}
            getRowId={row => row.id ?? `main-${row.login}`}
            getRowLabel={row => row.login}
            searchable
            searchPlaceholder={bi(locale, 'Search Web Disk accounts...', 'بحث في حسابات Web Disk...')}
            searchMatcher={(row, q) => row.login.toLowerCase().includes(q) || row.directory.toLowerCase().includes(q)}
            pageSize={25}
            toolbarExtra={
              view ? (
                <span className="text-[12px] leading-[18px] text-muted tabular-nums">
                  {bi(locale, `Port ${formatNumber(view.port, locale)} · HTTPS`, `المنفذ ${formatNumber(view.port, locale)} · HTTPS`)}
                </span>
              ) : undefined
            }
          />

          {view && (
            <div className="grid grid-cols-1 lg:grid-cols-12 gap-6 items-start">
              <Card className="lg:col-span-7">
                <CardHeader
                  title={bi(locale, 'WebDAV Endpoints & TLS Connection', 'نقاط اتصال WebDAV والتشفير')}
                  subtitle={bi(locale, 'Connect your operating system file browser over HTTPS using Basic authentication.', 'اتصل عبر HTTPS من مدير الملفات في نظام التشغيل.')}
                />
                <CardBody className="space-y-1">
                  <FactRow
                    label={bi(locale, 'Server port & authentication', 'المنفذ ونوع المصادقة')}
                    value={
                      <span className="inline-flex flex-wrap items-center gap-2">
                        <StatusBadge tone="ok" label={bi(locale, 'Basic over TLS (HTTPS)', 'Basic عبر TLS (HTTPS)')} icon={<Lock className="size-3.5" />} />
                        <Bdi className="font-mono text-[13px]">{`:${formatNumber(view.port, locale)}`}</Bdi>
                      </span>
                    }
                  />
                  {view.addresses.length === 0 ? (
                    <FactRow
                      label={bi(locale, 'Served WebDAV endpoints', 'عناوين WebDAV المتاحة')}
                      value={
                        <span className="text-warn text-[13px]">
                          {bi(locale, 'No domain has an active SSL certificate yet. Install SSL to serve Web Disk.', 'لا يوجد نطاق بشهادة SSL نشطة بعد. ثبّت شهادة SSL لتفعيل Web Disk.')}
                        </span>
                      }
                    />
                  ) : (
                    view.addresses.map(addr => (
                      <FactRow
                        key={addr.domain}
                        label={addr.domain}
                        value={<Bdi className="font-mono text-[13px]">{addr.url}</Bdi>}
                        actions={<CopyValueButton value={addr.url} locale={locale} />}
                      />
                    ))
                  )}
                  {view.unsecuredDomains.length > 0 && (
                    <FactRow
                      label={bi(locale, 'Domains without SSL certificate (not served)', 'نطاقات بدون شهادة SSL (غير مفعّلة)')}
                      value={<Bdi className="font-mono text-[12px] text-muted">{view.unsecuredDomains.join(', ')}</Bdi>}
                    />
                  )}
                </CardBody>
              </Card>

              <Card className="lg:col-span-5">
                <CardHeader
                  title={bi(locale, 'Quick Client Scripts & Profiles', 'ملفات الإعداد السريع للعملاء')}
                  subtitle={bi(locale, 'Download OS connection helpers for the primary WebDAV endpoint.', 'نزّل ملفات الاتصال لنظام التشغيل الخاص بك.')}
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
                      {bi(locale, 'Windows (.vbs)', 'ويندوز (.vbs)')}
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
                      {bi(locale, 'Apple (.mobileconfig)', 'أبل (.mobileconfig)')}
                    </Button>
                    {davProfileUrl && (
                      <a
                        href={davProfileUrl}
                        download="calendars-contacts.mobileconfig"
                        className="ds-btn ds-btn--ghost ds-btn--sm"
                      >
                        <Globe className="size-3.5" aria-hidden="true" />
                        <span>{bi(locale, 'CalDAV/CardDAV .mobileconfig', 'ملف CalDAV/CardDAV')}</span>
                      </a>
                    )}
                  </div>
                  <div className="rounded-control bg-subtle border border-line p-3 text-[13px] leading-[20px] text-text-2 space-y-1.5">
                    <div className="font-semibold text-text flex items-center gap-1.5">
                      <HardDrive className="size-4 text-accent" aria-hidden="true" />
                      <span>{bi(locale, 'Desktop connection steps', 'خطوات الاتصال من سطح المكتب')}</span>
                    </div>
                    <p className="m-0">
                      {bi(
                        locale,
                        'macOS Finder: Go -> Connect to Server (Cmd+K) -> enter the HTTPS WebDAV URL.',
                        'macOS Finder: انتقل إلى Connect to Server (Cmd+K) وأدخل رابط HTTPS WebDAV.',
                      )}
                    </p>
                    <p className="m-0">
                      {bi(
                        locale,
                        'Windows: Run the downloaded .vbs script or Map Network Drive with the HTTPS URL.',
                        'Windows: شغّل ملف .vbs المُنزّل أو استخدم Map Network Drive برابط HTTPS.',
                      )}
                    </p>
                  </div>
                </CardBody>
              </Card>
            </div>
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
            ? bi(locale, `Edit ${editingLogin.login}`, `تعديل ${editingLogin.login}`)
            : bi(locale, 'Create Web Disk account', 'إنشاء حساب Web Disk')
        }
        description={bi(locale, 'Web Disk accounts share directory settings cleanly without granting panel login.', 'تتيح حسابات Web Disk الوصول للملفات دون منح صلاحية دخول لوحة التحكم.')}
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
              <Field label={bi(locale, 'Username', 'اسم المستخدم')} required>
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
              <Field label={bi(locale, 'Domain', 'النطاق')} required>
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
                ? bi(locale, 'New password (optional)', 'كلمة مرور جديدة (اختياري)')
                : bi(locale, 'Password', 'كلمة المرور')
            }
            required={!editingLogin}
            hint={
              editingLogin
                ? bi(locale, 'Leave empty to keep the current password.', 'اتركه فارغاً للإبقاء على كلمة المرور الحالية.')
                : bi(locale, 'Minimum 8 characters.', '8 أحرف على الأقل.')
            }
          >
            {({ id, describedBy }) => (
              <Input
                id={id}
                type="password"
                value={password}
                onChange={e => setPassword(e.target.value)}
                aria-describedby={describedBy}
                allowPasswordToggle
                technicalLtr
              />
            )}
          </Field>

          <Field
            label={bi(locale, 'Home directory', 'المجلد الرئيسي')}
            required
            hint={bi(locale, 'Relative to account home (created if missing).', 'مسار نسبي داخل مجلد الحساب.')}
          >
            {({ id, describedBy }) => (
              <Input
                id={id}
                value={directory}
                onChange={e => setDirectory(e.target.value)}
                aria-describedby={describedBy}
                placeholder="public_html"
                technicalLtr
              />
            )}
          </Field>

          <Switch
            checked={readOnly}
            onCheckedChange={setReadOnly}
            label={bi(locale, 'Read-only access', 'صلاحية القراءة فقط')}
            description={bi(locale, 'Prevents uploading, modifying, or deleting files over WebDAV.', 'يمنع رفع أو تعديل أو حذف الملفات عبر WebDAV.')}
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
        description={bi(locale, 'WebDAV connection details and downloadable scripts.', 'تفاصيل اتصال WebDAV وملفات التهيئة.')}
        footer={
          <Button variant="primary" onClick={() => setSetupLogin(null)}>
            {t('common.close')}
          </Button>
        }
      >
        {setupLogin && view && (
          <div className="space-y-4">
            <FactRow
              label={bi(locale, 'Server URL', 'رابط الخادم')}
              value={<Bdi className="font-mono">{primaryAddress?.url ?? '—'}</Bdi>}
              actions={primaryAddress ? <CopyValueButton value={primaryAddress.url} locale={locale} /> : undefined}
            />
            <FactRow
              label={bi(locale, 'Username', 'اسم المستخدم')}
              value={<Bdi className="font-mono">{setupLogin.login}</Bdi>}
              actions={<CopyValueButton value={setupLogin.login} locale={locale} />}
            />
            <FactRow
              label={bi(locale, 'Directory', 'المجلد')}
              value={<Bdi className="font-mono">{setupLogin.kind === 'main' ? '/' : (setupLogin.directory || '/')}</Bdi>}
            />
            <FactRow
              label={bi(locale, 'Port & TLS', 'المنفذ والتشفير')}
              value={<Bdi className="font-mono">{`${formatNumber(view.port, locale)} (HTTPS)`}</Bdi>}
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
                  {bi(locale, 'Download .vbs script', 'تنزيل سكربت .vbs')}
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
                  {bi(locale, 'Download .mobileconfig', 'تنزيل .mobileconfig')}
                </Button>
              </div>
            )}
          </div>
        )}
      </Drawer>

      <ConfirmDialog
        open={deleteTarget !== null}
        onOpenChange={(open) => {
          if (!open) setDeleteTarget(null)
        }}
        title={bi(locale, 'Remove Web Disk account?', 'إزالة حساب Web Disk؟')}
        description={
          deleteTarget?.otherServices.length
            ? bi(
                locale,
                'Removes Web Disk access from this login while keeping its Email and FTP services.',
                'يزيل صلاحية Web Disk من هذا الحساب مع الإبقاء على خدمات البريد وFTP.',
              )
            : bi(
                locale,
                'Deletes this Web Disk login. Files in its directory stay in place.',
                'يحذف حساب Web Disk هذا مع بقاء الملفات في مجلدها.',
              )
        }
        targetLabel={deleteTarget?.login}
        confirmLabel={t('common.delete')}
        destructive
        onConfirm={handleConfirmDelete}
      />
    </div>
  )
}
