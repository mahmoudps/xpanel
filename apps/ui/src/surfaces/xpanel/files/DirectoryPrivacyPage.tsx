import { Lock, Plus, RefreshCw, Shield, Trash2, Unlock, UserPlus } from 'lucide-react'
import { useCallback, useMemo, useState } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { CodeBlock } from '../../../components/CodeBlock.tsx'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { DataTable, type DataTableColumn } from '../../../components/DataTable.tsx'
import { Dialog } from '../../../components/Dialog.tsx'
import { Drawer } from '../../../components/Drawer.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Field } from '../../../components/Field.tsx'
import { Input } from '../../../components/Input.tsx'
import { LiveReadState } from '../../../components/LiveReadState.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { Switch } from '../../../components/Switch.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { apiGet, apiPut } from '../../../lib/api-client.ts'
import { useAuth } from '../../../lib/auth-context.tsx'
import { formatNumber } from '../../../lib/formatters.ts'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { LeechProtectionSection } from '../ops/SecurityPages.tsx'
import {
  bi,
  FilesLoadError,
  FilesTableLoading,
  formatApiError,
  normalizeAccountPath,
  useFilePageMeta,
  type WorkspacePageProps,
} from './shared.tsx'
import { FolderPathField } from './FolderPathField.tsx'

interface DirectoryPrivacyRoot {
  readonly domain: string
  readonly path: string
}

interface DirectoryPrivacyConflict {
  readonly code: string
  readonly line?: number
}

interface DirectoryPrivacyEntry {
  readonly path: string
  readonly enabled: boolean
  readonly authName: string
  readonly users: readonly string[]
  readonly revision: string
  readonly conflict: DirectoryPrivacyConflict | null
  readonly directives: readonly string[]
  readonly url: { readonly domain: string; readonly path: string } | null
}

interface DirectoryPrivacyView {
  readonly context: { readonly accountId: string; readonly username: string }
  readonly roots: readonly DirectoryPrivacyRoot[]
  readonly capabilities: { readonly canSave: boolean; readonly reason: 'engine' | 'inactive' | null }
  readonly directories: readonly DirectoryPrivacyEntry[]
  readonly application: {
    readonly status: 'read' | 'saved'
    readonly httpStatus: number | null
    readonly protectionVerified: boolean | null
  }
}

interface DraftUser {
  readonly username: string
  readonly password: string
  readonly existing: boolean
}

const USERNAME_RE = /^[A-Za-z0-9._-]{1,64}$/
const ACCOUNT_USERNAME_RE = /^[a-z][a-z0-9]{0,15}$/

export function DirectoryPrivacyPage(props: WorkspacePageProps) {
  const { locale, t, pageTitle, capabilityState, breadcrumbs } = useFilePageMeta(props)
  const { principal } = useAuth()
  const { pushToast } = useToast()

  const username = principal?.username ?? ''
  const validUsername = ACCOUNT_USERNAME_RE.test(username)
  const endpoint = `/api/web-features/${encodeURIComponent(username)}/directory-privacy`

  const { data: view, loading, error: rawLoadError, reload: loadDirectories } = useLiveResource(async (signal) => {
    if (!validUsername) {
      throw new Error(bi(locale, 'Directory privacy requires an active hosting account context.', 'تتطلب خصوصية المجلدات سياق حساب استضافة نشط.'))
    }
    return apiGet<DirectoryPrivacyView>(endpoint, { signal })
  }, { topics: ['state', 'job'], deps: [endpoint, validUsername] })
  const loadError = useMemo(
    () => (rawLoadError ? formatApiError(rawLoadError, locale) : null),
    [rawLoadError, locale],
  )
  const [lastVerification, setLastVerification] = useState<DirectoryPrivacyView['application'] | null>(null)

  // Add Directory Dialog
  const [addOpen, setAddOpen] = useState(false)
  const [addPath, setAddPath] = useState('')
  const [addAuthName, setAddAuthName] = useState('Protected Area')
  const [addUser, setAddUser] = useState('')
  const [addPass, setAddPass] = useState('')
  const [addBusy, setAddBusy] = useState(false)
  const [addError, setAddError] = useState<string | null>(null)

  // Edit / Manage Users Drawer
  const [editingDir, setEditingDir] = useState<DirectoryPrivacyEntry | null>(null)
  const [editEnabled, setEditEnabled] = useState(true)
  const [editAuthName, setEditAuthName] = useState('')
  const [editUsers, setEditUsers] = useState<DraftUser[]>([])
  const [newHtUser, setNewHtUser] = useState('')
  const [newHtPass, setNewHtPass] = useState('')
  const [editBusy, setEditBusy] = useState(false)
  const [editError, setEditError] = useState<string | null>(null)

  // Directives Preview Dialog
  const [previewDir, setPreviewDir] = useState<DirectoryPrivacyEntry | null>(null)

  // Remove Protection ConfirmDialog
  const [removeTarget, setRemoveTarget] = useState<DirectoryPrivacyEntry | null>(null)

  const openEditorDrawer = useCallback((entry: DirectoryPrivacyEntry) => {
    setEditingDir(entry)
    setEditEnabled(entry.enabled)
    setEditAuthName(entry.authName || 'Protected Area')
    setEditUsers(entry.users.map(u => ({ username: u, password: '', existing: true })))
    setNewHtUser('')
    setNewHtPass('')
    setEditError(null)
  }, [])

  const handleSaveDirectory = async () => {
    if (!editingDir || editBusy) return
    setEditError(null)
    const prompt = editAuthName.trim()
    if (editEnabled && (!prompt || prompt.length > 128 || /["\\]/.test(prompt))) {
      setEditError(bi(
        locale,
        'Enter a protected area label (1 to 128 characters without quotes or backslashes).',
        'أدخل عنوان المنطقة المحمية (1 إلى 128 حرفاً بدون علامات اقتباس أو شرطة مائلة عكسية).',
      ))
      return
    }
    for (const user of editUsers) {
      if (!USERNAME_RE.test(user.username)) {
        setEditError(bi(locale, `Invalid username: ${user.username}`, `اسم مستخدم غير صالح: ${user.username}`))
        return
      }
      if (!user.existing && user.password.length < 8) {
        setEditError(bi(locale, `Enter a password of at least 8 characters for ${user.username}.`, `أدخل كلمة مرور من 8 أحرف على الأقل للمستخدم ${user.username}.`))
        return
      }
      if (user.password && user.password.length < 8) {
        setEditError(bi(locale, `New password for ${user.username} must be at least 8 characters.`, `يجب أن تكون كلمة المرور الجديدة للمستخدم ${user.username} من 8 أحرف على الأقل.`))
        return
      }
    }

    setEditBusy(true)
    try {
      const saved = await apiPut<DirectoryPrivacyView>(endpoint, {
        path: editingDir.path,
        expectedRevision: editingDir.revision,
        enabled: editEnabled,
        authName: prompt,
        users: editUsers.map(u => (u.password ? { username: u.username, password: u.password } : { username: u.username })),
      })
      setLastVerification(saved.application)
      setEditingDir(null)
      await loadDirectories()
      pushToast({
        title: bi(locale, 'Directory privacy updated', 'تم تحديث خصوصية المجلد'),
        description: saved.application.protectionVerified === true
          ? bi(locale, 'Verified: Apache requires authentication (HTTP 401).', 'تم التحقق: يطلب الخادم مصادقة (HTTP 401).')
          : editingDir.path,
        tone: saved.application.protectionVerified === false ? 'warn' : 'ok',
      })
    } catch (err) {
      setEditError(formatApiError(err, locale).message)
    } finally {
      setEditBusy(false)
    }
  }

  const handleAddDirectory = async () => {
    if (addBusy) return
    setAddError(null)
    let cleanPath: string
    try {
      cleanPath = normalizeAccountPath(addPath)
    } catch {
      setAddError(bi(locale, 'Enter a valid account-relative folder path.', 'أدخل مسار مجلد نسبي صالح داخل الحساب.'))
      return
    }
    if (!cleanPath) {
      setAddError(bi(locale, 'Folder path is required (for example public_html/private).', 'مسار المجلد مطلوب (مثال: public_html/private).'))
      return
    }
    const prompt = addAuthName.trim()
    if (!prompt || prompt.length > 128 || /["\\]/.test(prompt)) {
      setAddError(bi(locale, 'Enter a protected area label without quotes or backslashes.', 'أدخل عنواناً صالحاً بدون علامات اقتباس أو شرطة مائلة عكسية.'))
      return
    }
    const htUser = addUser.trim()
    if (!USERNAME_RE.test(htUser)) {
      setAddError(bi(locale, 'Username may contain letters, digits, dot, dash, or underscore.', 'اسم المستخدم يجب أن يحتوي على أحرف أو أرقام أو نقطة أو شرطة.'))
      return
    }
    if (addPass.length < 8) {
      setAddError(bi(locale, 'Password must be at least 8 characters.', 'كلمة المرور يجب أن تكون 8 أحرف على الأقل.'))
      return
    }

    setAddBusy(true)
    try {
      const probed = await apiGet<DirectoryPrivacyView>(`${endpoint}?path=${encodeURIComponent(cleanPath)}`)
      const target = probed.directories[0]
      if (!target) {
        throw new Error(bi(locale, 'Folder inspection returned no target.', 'لم يُعثر على بيانات المجلد.'))
      }
      if (target.conflict) {
        throw new Error(bi(locale, `Folder has an existing conflict: ${target.conflict.code}`, `يوجد تعارض في المجلد: ${target.conflict.code}`))
      }
      const saved = await apiPut<DirectoryPrivacyView>(endpoint, {
        path: target.path,
        expectedRevision: target.revision,
        enabled: true,
        authName: prompt,
        users: [{ username: htUser, password: addPass }],
      })
      setLastVerification(saved.application)
      setAddOpen(false)
      setAddPath('')
      setAddUser('')
      setAddPass('')
      await loadDirectories()
      pushToast({
        title: bi(locale, 'Directory protected', 'تمت حماية المجلد'),
        description: target.path,
        tone: 'ok',
      })
    } catch (err) {
      setAddError(formatApiError(err, locale).message)
    } finally {
      setAddBusy(false)
    }
  }

  const handleAddDrawerUser = () => {
    setEditError(null)
    const u = newHtUser.trim()
    if (!USERNAME_RE.test(u)) {
      setEditError(bi(locale, 'Username may contain letters, digits, dot, dash, or underscore.', 'اسم المستخدم غير صالح.'))
      return
    }
    if (editUsers.some(item => item.username === u)) {
      setEditError(bi(locale, 'That user is already in the list.', 'هذا المستخدم موجود بالفعل.'))
      return
    }
    if (newHtPass.length < 8) {
      setEditError(bi(locale, 'Password must be at least 8 characters.', 'كلمة المرور يجب أن تكون 8 أحرف على الأقل.'))
      return
    }
    setEditUsers(prev => [...prev, { username: u, password: newHtPass, existing: false }])
    setNewHtUser('')
    setNewHtPass('')
  }

  const handleConfirmRemove = async () => {
    if (!removeTarget) return
    const saved = await apiPut<DirectoryPrivacyView>(endpoint, {
      path: removeTarget.path,
      expectedRevision: removeTarget.revision,
      enabled: false,
      authName: '',
      users: [],
    })
    setLastVerification(saved.application)
    await loadDirectories()
    pushToast({
      title: bi(locale, 'Directory protection removed', 'تمت إزالة حماية المجلد'),
      description: removeTarget.path,
      tone: 'ok',
    })
  }

  const canSave = view?.capabilities.canSave !== false

  const columns = useMemo<DataTableColumn<DirectoryPrivacyEntry>[]>(() => [
    {
      id: 'path',
      header: bi(locale, 'Directory', 'المجلد'),
      sortValue: row => row.path,
      mobileRole: 'primary',
      cell: row => (
        <div className="min-w-0 space-y-0.5">
          <div className="font-mono text-[13px] leading-[20px] font-semibold text-text truncate">
            <Bdi>{row.path}</Bdi>
          </div>
          {row.url && (
            <div className="font-mono text-[12px] leading-[18px] text-muted truncate">
              <Bdi>{`${row.url.domain}${row.url.path}`}</Bdi>
            </div>
          )}
        </div>
      ),
    },
    {
      id: 'authName',
      header: bi(locale, 'Prompt label', 'عنوان المصادقة'),
      sortValue: row => row.authName,
      mobileRole: 'secondary',
      cell: row => <span className="text-[13px] leading-[20px] text-text-2">{row.authName || '—'}</span>,
    },
    {
      id: 'users',
      header: bi(locale, '.htpasswd users', 'مستخدمو .htpasswd'),
      sortValue: row => row.users.length,
      align: 'end',
      numeric: true,
      mobileRole: 'metric',
      cell: row => (
        <span className="text-[13px] leading-[20px] text-text-2 tabular-nums">
          <Bdi>{formatNumber(row.users.length, locale)}</Bdi>
        </span>
      ),
    },
    {
      id: 'status',
      header: t('common.status'),
      sortValue: row => (row.conflict ? 'conflict' : row.enabled ? 'enabled' : 'disabled'),
      cell: row => {
        if (row.conflict) {
          return <StatusBadge tone="warn" label={bi(locale, `Review: ${row.conflict.code}`, `مراجعة: ${row.conflict.code}`)} />
        }
        return row.enabled
          ? <StatusBadge tone="ok" label={bi(locale, 'Protected', 'محمي')} icon={<Lock className="size-3.5" />} />
          : <StatusBadge tone="neutral" label={t('common.disabled')} icon={<Unlock className="size-3.5" />} />
      },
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
            disabled={!canSave || row.conflict !== null}
            onClick={() => openEditorDrawer(row)}
          >
            {bi(locale, 'Manage users', 'إدارة المستخدمين')}
          </Button>
          {row.directives.length > 0 && (
            <Button
              variant="ghost"
              size="sm"
              onClick={() => setPreviewDir(row)}
            >
              {bi(locale, '.htaccess', '.htaccess')}
            </Button>
          )}
          <Button
            variant="ghost"
            size="sm"
            className="text-bad hover:bg-bad-soft"
            disabled={!canSave || row.conflict !== null}
            aria-label={bi(locale, `Remove protection for ${row.path}`, `إزالة الحماية عن ${row.path}`)}
            onClick={() => setRemoveTarget(row)}
          >
            <Trash2 className="size-3.5" />
          </Button>
        </div>
      ),
    },
  ], [locale, t, canSave, openEditorDrawer])

  return (
    <div className="space-y-4">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={
          <div className="inline-flex flex-wrap items-center gap-2">
            <LiveReadState state={capabilityState} />
            {view && !view.capabilities.canSave && (
              <StatusBadge
                tone="warn"
                label={
                  view.capabilities.reason === 'engine'
                    ? bi(locale, 'Requires Apache engine', 'يتطلب خادم Apache')
                    : bi(locale, 'Account inactive', 'الحساب غير نشط')
                }
              />
            )}
            {lastVerification?.protectionVerified === true && (
              <StatusBadge tone="ok" label={bi(locale, 'HTTP 401 verified', 'تم التحقق HTTP 401')} />
            )}
          </div>
        }
        primaryAction={{
          label: bi(locale, 'Protect a directory', 'حماية مجلد'),
          icon: <Plus className="size-4" />,
          disabled: !validUsername || !canSave,
          onClick: () => {
            setAddError(null)
            setAddPath(view?.roots[0]?.path ?? 'public_html/')
            setAddOpen(true)
          },
        }}
        secondaryActions={[
          {
            id: 'refresh',
            label: t('common.refresh'),
            icon: <RefreshCw className="size-4" />,
            onSelect: () => {
              void loadDirectories()
            },
          },
        ]}
      />

      {loading ? (
        <FilesTableLoading rows={5} columns={5} />
      ) : loadError ? (
        // Keep the five-row skeleton's height so the error does not pull the leech card up.
        <div className="min-h-[236px]">
          <FilesLoadError error={loadError} onRetry={loadDirectories} />
        </div>
      ) : (
        <DataTable
          rows={view?.directories ?? []}
          columns={columns}
          getRowId={row => row.path}
          getRowLabel={row => row.path}
          searchable
          searchPlaceholder={bi(locale, 'Search protected folders...', 'بحث في المجلدات المحمية...')}
          searchMatcher={(row, q) => row.path.toLowerCase().includes(q) || row.authName.toLowerCase().includes(q)}
          pageSize={25}
          emptyTitle={bi(locale, 'No protected directories', 'لا توجد مجلدات محمية')}
          emptyDescription={bi(
            locale,
            'Password-protect a folder inside your site root to require .htpasswd credentials.',
            'احمِ أي مجلد بكلمة مرور لطلب بيانات اعتماد .htpasswd عند زيارته.',
          )}
          emptyAction={
            <Button
              variant="primary"
              size="sm"
              disabled={!canSave}
              onClick={() => {
                setAddError(null)
                setAddPath(view?.roots[0]?.path ?? 'public_html/')
                setAddOpen(true)
              }}
            >
              {bi(locale, 'Protect a directory', 'حماية مجلد')}
            </Button>
          }
          toolbarExtra={
            view?.roots.length ? (
              <span className="text-[12px] leading-[18px] text-muted">
                {bi(locale, `${formatNumber(view.roots.length, locale)} document root(s)`, `${formatNumber(view.roots.length, locale)} جذور مواقع`)}
              </span>
            ) : undefined
          }
        />
      )}

      <LeechProtectionSection />

      {/* Protect New Directory Dialog */}
      <Dialog
        open={addOpen}
        onOpenChange={(open) => {
          if (!addBusy) setAddOpen(open)
        }}
        title={bi(locale, 'Protect a directory', 'حماية مجلد بكلمة مرور')}
        description={bi(
          locale,
          'Writes the folder .htaccess authentication block and stores hashed credentials in ~/.htpasswds.',
          'يكتب إعدادات المصادقة في .htaccess ويحفظ كلمات المرور المشفرة في ~/.htpasswds.',
        )}
        footer={
          <>
            <Button variant="secondary" onClick={() => setAddOpen(false)} disabled={addBusy}>
              {t('common.cancel')}
            </Button>
            <Button variant="primary" loading={addBusy} onClick={() => { void handleAddDirectory() }}>
              {bi(locale, 'Enable protection', 'تفعيل الحماية')}
            </Button>
          </>
        }
      >
        <div className="ds-form">
          {view && view.roots.length > 0 && (
            <div className="flex flex-wrap gap-2">
              {view.roots.map(root => (
                <Button
                  key={`${root.domain}:${root.path}`}
                  variant="secondary"
                  size="sm"
                  onClick={() => setAddPath(root.path)}
                >
                  <Bdi className="font-mono">{root.path}</Bdi>
                </Button>
              ))}
            </div>
          )}

          <FolderPathField
            label={bi(locale, 'Folder path', 'مسار المجلد')}
            required
            hint={bi(locale, 'Account-relative path inside a site document root.', 'مسار نسبي داخل جذر الموقع.')}
            value={addPath}
            onChange={setAddPath}
            placeholder="public_html/admin"
            autoFocus
          />

          <Field label={bi(locale, 'Authentication prompt name', 'اسم منطقة المصادقة')} required>
            {({ id }) => (
              <Input
                id={id}
                value={addAuthName}
                onChange={e => setAddAuthName(e.target.value)}
                placeholder={bi(locale, 'Protected Area', 'منطقة محمية')}
              />
            )}
          </Field>

          <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
            <Field label={bi(locale, 'Authorized username', 'اسم المستخدم المصرح له')} required>
              {({ id }) => (
                <Input
                  id={id}
                  value={addUser}
                  onChange={e => setAddUser(e.target.value)}
                  placeholder="admin"
                  technicalLtr
                />
              )}
            </Field>
            <Field label={bi(locale, 'Password (min 8 chars)', 'كلمة المرور (8 أحرف على الأقل)')} required>
              {({ id }) => (
                <Input
                  id={id}
                  type="password"
                  value={addPass}
                  onChange={e => setAddPass(e.target.value)}
                  technicalLtr
                  onGenerate={setAddPass}
                />
              )}
            </Field>
          </div>

          {addError && <ErrorState message={addError} />}
        </div>
      </Dialog>

      {/* Edit Directory & .htpasswd Users Drawer */}
      <Drawer
        open={editingDir !== null}
        onOpenChange={(open) => {
          if (!open && !editBusy) setEditingDir(null)
        }}
        title={editingDir ? editingDir.path : ''}
        description={bi(locale, 'Manage password protection and .htpasswd user accounts.', 'إدارة حماية المجلد وحسابات مستخدمي .htpasswd.')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setEditingDir(null)} disabled={editBusy}>
              {t('common.cancel')}
            </Button>
            <Button variant="primary" loading={editBusy} onClick={() => { void handleSaveDirectory() }}>
              {t('common.save')}
            </Button>
          </>
        }
      >
        <div className="space-y-6">
          <Switch
            checked={editEnabled}
            onCheckedChange={setEditEnabled}
            label={bi(locale, 'Require password authentication', 'تفعيل المصادقة بكلمة مرور')}
            description={bi(locale, 'Disabling keeps the .htpasswd user list saved.', 'التعطيل يحتفظ بقائمة المستخدمين في .htpasswd.')}
          />

          <Field label={bi(locale, 'Authentication prompt label', 'عنوان نافذة المصادقة')} required={editEnabled}>
            {({ id }) => (
              <Input
                id={id}
                value={editAuthName}
                onChange={e => setEditAuthName(e.target.value)}
                disabled={!editEnabled}
              />
            )}
          </Field>

          <div className="space-y-3 pt-2 border-t border-line">
            <h2 className="text-[16px] leading-[24px] font-semibold text-text flex items-center gap-2">
              <Shield className="size-4 text-accent" aria-hidden="true" />
              <span>{bi(locale, 'Authorized .htpasswd users', 'المستخدمون المصرح لهم (.htpasswd)')}</span>
            </h2>

            {editUsers.length === 0 ? (
              <p className="text-[13px] leading-[20px] text-muted">
                {bi(locale, 'No users configured yet. Add a user below.', 'لا يوجد مستخدمون بعد. أضف مستخدماً أدناه.')}
              </p>
            ) : (
              <div className="space-y-3">
                {editUsers.map((user, idx) => (
                  <div key={user.username} className="rounded-control border border-line bg-subtle p-3 space-y-2">
                    <div className="flex items-center justify-between gap-2">
                      <Bdi className="font-mono text-[13px] leading-[20px] font-semibold text-text">
                        {user.username}
                      </Bdi>
                      <Button
                        variant="ghost"
                        size="sm"
                        className="text-bad hover:bg-bad-soft"
                        onClick={() => setEditUsers(prev => prev.filter((_, i) => i !== idx))}
                      >
                        {t('common.delete')}
                      </Button>
                    </div>
                    <Field
                      label={
                        user.existing
                          ? bi(locale, 'New password (optional)', 'كلمة مرور جديدة (اختياري)')
                          : bi(locale, 'Password (required)', 'كلمة المرور (مطلوب)')
                      }
                    >
                      {({ id }) => (
                        <Input
                          id={id}
                          type="password"
                          value={user.password}
                          allowPasswordToggle
                          technicalLtr
                          placeholder={
                            user.existing
                              ? bi(locale, 'Leave empty to keep current password', 'اتركه فارغاً للإبقاء على الحالية')
                              : bi(locale, 'Minimum 8 characters', '8 أحرف على الأقل')
                          }
                          onChange={(e) => {
                            const nextVal = e.target.value
                            setEditUsers(prev => prev.map((row, i) => (i === idx ? { ...row, password: nextVal } : row)))
                          }}
                          onGenerate={generated =>
                            setEditUsers(prev => prev.map((row, i) => (i === idx ? { ...row, password: generated } : row)))
                          }
                        />
                      )}
                    </Field>
                  </div>
                ))}
              </div>
            )}

            <div className="rounded-card border border-line p-3 space-y-3">
              <div className="text-[13px] leading-[20px] font-semibold text-text">
                {bi(locale, 'Add .htpasswd user', 'إضافة مستخدم .htpasswd')}
              </div>
              <Field label={bi(locale, 'Username', 'اسم المستخدم')}>
                {({ id }) => (
                  <Input
                    id={id}
                    value={newHtUser}
                    onChange={e => setNewHtUser(e.target.value)}
                    placeholder="member"
                    technicalLtr
                  />
                )}
              </Field>
              <Field label={bi(locale, 'Password', 'كلمة المرور')}>
                {({ id }) => (
                  <Input
                    id={id}
                    type="password"
                    value={newHtPass}
                    onChange={e => setNewHtPass(e.target.value)}
                    technicalLtr
                    onGenerate={setNewHtPass}
                  />
                )}
              </Field>
              <Button
                variant="secondary"
                size="sm"
                leadingIcon={<UserPlus className="size-3.5" />}
                onClick={handleAddDrawerUser}
              >
                {bi(locale, 'Add user to list', 'إضافة للقائمة')}
              </Button>
            </div>
          </div>

          {editError && <ErrorState message={editError} />}
        </div>
      </Drawer>

      {/* .htaccess Directives Preview Dialog */}
      <Dialog
        open={previewDir !== null}
        onOpenChange={(open) => {
          if (!open) setPreviewDir(null)
        }}
        title={previewDir ? `${previewDir.path}/.htaccess` : ''}
        footer={
          <Button variant="primary" onClick={() => setPreviewDir(null)}>
            {t('common.close')}
          </Button>
        }
      >
        <CodeBlock title={bi(locale, 'Directory protection', 'حماية المجلد')} language="Apache" code={previewDir?.directives.join('\n') ?? ''} />
      </Dialog>

      <ConfirmDialog
        reversible={false}
        open={removeTarget !== null}
        onOpenChange={(open) => {
          if (!open) setRemoveTarget(null)
        }}
        title={bi(locale, 'Remove directory protection?', 'إزالة حماية المجلد؟')}
        description={bi(
          locale,
          'Anyone can open this folder without a password, and its users are deleted. This cannot be undone, but you can protect the folder again.',
          'يصبح هذا المجلد متاحًا للجميع دون كلمة مرور، ويُحذف مستخدموه. لا يمكن التراجع، لكن يمكنك حماية المجلد من جديد.',
        )}
        targetLabel={removeTarget?.path ?? ''}
        confirmLabel={bi(locale, 'Remove protection', 'إزالة الحماية')}
        destructive
        onConfirm={handleConfirmRemove}
      />
    </div>
  )
}
