import { Lock, Plus, RefreshCw, Shield, Trash2, Unlock, UserPlus } from 'lucide-react'
import { useCallback, useMemo, useState } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { CodeBlock } from '../../../components/CodeBlock.tsx'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { DataTable, type DataTableColumn, type RowAction } from '../../../components/DataTable.tsx'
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
import { isLimitedMember } from '../../../lib/member-role.ts'
import { LeechProtectionSection } from '../ops/SecurityPages.tsx'
import {
  FilesLoadError,
  FilesTableLoading,
  formatApiError,
  normalizeAccountPath,
  useFilePageMeta,
  type WorkspacePageProps,
} from './shared.tsx'
import { FolderPathField } from './FolderPathField.tsx'
import { translate } from '../../../lib/i18n.tsx'
import './messages.ts'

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
      throw new Error(translate(locale, 'xpanelFiles.directoryPrivacy.directoryPrivacyRequiresActiveHosting'))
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
      setEditError(translate(locale, 'xpanelFiles.directoryPrivacy.enterProtectedAreaLabel1'))
      return
    }
    for (const user of editUsers) {
      if (!USERNAME_RE.test(user.username)) {
        setEditError(translate(locale, 'xpanelFiles.directoryPrivacy.invalidUsernameUsername', { username: user.username }))
        return
      }
      if (!user.existing && user.password.length < 8) {
        setEditError(translate(locale, 'xpanelFiles.directoryPrivacy.enterPasswordLeast8Characters', { username: user.username }))
        return
      }
      if (user.password && user.password.length < 8) {
        setEditError(translate(locale, 'xpanelFiles.directoryPrivacy.newPasswordUsernameMustLeast', { username: user.username }))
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
        title: translate(locale, 'xpanelFiles.directoryPrivacy.directoryPrivacyUpdated'),
        description: saved.application.protectionVerified === true
          ? translate(locale, 'xpanelFiles.directoryPrivacy.verifiedApacheRequiresAuthenticationHttp')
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
      setAddError(translate(locale, 'xpanelFiles.directoryPrivacy.enterValidAccountrelativeFolderPath'))
      return
    }
    if (!cleanPath) {
      setAddError(translate(locale, 'xpanelFiles.directoryPrivacy.folderPathRequiredExamplePublic'))
      return
    }
    const prompt = addAuthName.trim()
    if (!prompt || prompt.length > 128 || /["\\]/.test(prompt)) {
      setAddError(translate(locale, 'xpanelFiles.directoryPrivacy.enterProtectedAreaLabelWithout'))
      return
    }
    const htUser = addUser.trim()
    if (!USERNAME_RE.test(htUser)) {
      setAddError(translate(locale, 'xpanelFiles.directoryPrivacy.usernameMayContainLettersDigits'))
      return
    }
    if (addPass.length < 8) {
      setAddError(translate(locale, 'xpanelFiles.common.passwordMustLeast8Characters'))
      return
    }

    setAddBusy(true)
    try {
      const probed = await apiGet<DirectoryPrivacyView>(`${endpoint}?path=${encodeURIComponent(cleanPath)}`)
      const target = probed.directories[0]
      if (!target) {
        throw new Error(translate(locale, 'xpanelFiles.directoryPrivacy.folderInspectionReturnedNoTarget'))
      }
      if (target.conflict) {
        throw new Error(translate(locale, 'xpanelFiles.directoryPrivacy.folderHasExistingConflictCode', { code: target.conflict.code }))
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
        title: translate(locale, 'xpanelFiles.directoryPrivacy.directoryProtected'),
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
      setEditError(translate(locale, 'xpanelFiles.directoryPrivacy.usernameMayContainLettersDigitsDot'))
      return
    }
    if (editUsers.some(item => item.username === u)) {
      setEditError(translate(locale, 'xpanelFiles.directoryPrivacy.userAlreadyList'))
      return
    }
    if (newHtPass.length < 8) {
      setEditError(translate(locale, 'xpanelFiles.common.passwordMustLeast8Characters'))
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
      title: translate(locale, 'xpanelFiles.directoryPrivacy.directoryProtectionRemoved'),
      description: removeTarget.path,
      tone: 'ok',
    })
  }

  const canSave = view?.capabilities.canSave !== false

  const columns = useMemo<DataTableColumn<DirectoryPrivacyEntry>[]>(() => [
    {
      id: 'path',
      header: translate(locale, 'xpanelFiles.common.directory'),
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
      header: translate(locale, 'xpanelFiles.directoryPrivacy.promptLabel'),
      sortValue: row => row.authName,
      mobileRole: 'secondary',
      cell: row => <span className="text-[13px] leading-[20px] text-text-2">{row.authName || '—'}</span>,
    },
    {
      id: 'users',
      header: translate(locale, 'xpanelFiles.directoryPrivacy.htpasswdUsers'),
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
          return <StatusBadge tone="warn" label={translate(locale, 'xpanelFiles.directoryPrivacy.reviewCode', { code: row.conflict.code })} />
        }
        return row.enabled
          ? <StatusBadge tone="ok" label={translate(locale, 'xpanelFiles.directoryPrivacy.protected')} icon={<Lock className="size-3.5" />} />
          : <StatusBadge tone="neutral" label={t('common.disabled')} icon={<Unlock className="size-3.5" />} />
      },
    },
  ], [locale, t])

  const rowActions = useMemo<readonly RowAction<DirectoryPrivacyEntry>[]>(() => [
    {
      id: 'users',
      action: row => (
        <Button
          variant="secondary"
          size="sm"
          disabled={!canSave || row.conflict !== null}
          onClick={() => openEditorDrawer(row)}
        >
          {translate(locale, 'xpanelFiles.directoryPrivacy.manageUsers')}
        </Button>
      ),
    },
    {
      id: 'htaccess',
      action: row => row.directives.length > 0 && (
        <Button
          variant="ghost"
          size="sm"
          onClick={() => setPreviewDir(row)}
        >
          <Bdi>.htaccess</Bdi>
        </Button>
      ),
    },
    {
      id: 'remove',
      action: row => (
        <Button
          variant="ghost"
          size="sm"
          className="text-bad hover:bg-bad-soft"
          disabled={!canSave || row.conflict !== null}
          aria-label={translate(locale, 'xpanelFiles.directoryPrivacy.removeProtectionPath', { path: row.path })}
          onClick={() => setRemoveTarget(row)}
        >
          <Trash2 className="size-3.5" />
        </Button>
      ),
    },
  ], [locale, canSave, openEditorDrawer])

  return (
    <div className="space-y-6">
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
                    ? translate(locale, 'xpanelFiles.directoryPrivacy.requiresApacheEngine')
                    : translate(locale, 'xpanelFiles.directoryPrivacy.accountInactive')
                }
              />
            )}
            {lastVerification?.protectionVerified === true && (
              <StatusBadge tone="ok" label={translate(locale, 'xpanelFiles.directoryPrivacy.http401Verified')} />
            )}
          </div>
        }
        primaryAction={{
          label: translate(locale, 'xpanelFiles.directoryPrivacy.protectDirectory'),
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
        <FilesTableLoading rows={3} columns={5} />
      ) : loadError ? (
        // Keep the three-row skeleton's height so the error does not pull the leech card up.
        <div className="min-h-[236px]">
          <FilesLoadError error={loadError} onRetry={loadDirectories} />
        </div>
      ) : (
        <DataTable
          rows={view?.directories ?? []}
          columns={columns}
          rowActions={rowActions}
          getRowId={row => row.path}
          getRowLabel={row => row.path}
          searchable
          searchPlaceholder={translate(locale, 'xpanelFiles.directoryPrivacy.searchProtectedFolders')}
          searchMatcher={(row, q) => row.path.toLowerCase().includes(q) || row.authName.toLowerCase().includes(q)}
          pageSize={25}
          emptyTitle={translate(locale, 'xpanelFiles.directoryPrivacy.noProtectedDirectories')}
          emptyDescription={translate(locale, 'xpanelFiles.directoryPrivacy.passwordprotectFolderInsideSiteRoot')}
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
              {translate(locale, 'xpanelFiles.directoryPrivacy.protectDirectory')}
            </Button>
          }
          toolbarExtra={
            view?.roots.length ? (
              <span className="text-[12px] leading-[18px] text-muted">
                {translate(locale, 'xpanelFiles.directoryPrivacy.rootscountDocumentRootS', { rootsCount: formatNumber(view.roots.length, locale) })}
              </span>
            ) : undefined
          }
        />
      )}

      {!isLimitedMember(principal) && <LeechProtectionSection />}

      {/* Protect New Directory Dialog */}
      <Dialog
        open={addOpen}
        onOpenChange={(open) => {
          if (!addBusy) setAddOpen(open)
        }}
        title={translate(locale, 'xpanelFiles.directoryPrivacy.protectDirectoryTitle')}
        description={translate(locale, 'xpanelFiles.directoryPrivacy.writesFolderHtaccessAuthenticationBlock')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setAddOpen(false)} disabled={addBusy}>
              {t('common.cancel')}
            </Button>
            <Button variant="primary" loading={addBusy} onClick={() => { void handleAddDirectory() }}>
              {translate(locale, 'xpanelFiles.directoryPrivacy.enableProtection')}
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
            label={translate(locale, 'xpanelFiles.directoryPrivacy.folderPath')}
            required
            hint={translate(locale, 'xpanelFiles.directoryPrivacy.accountrelativePathInsideSiteDocument')}
            value={addPath}
            onChange={setAddPath}
            placeholder="public_html/admin"
            autoFocus
          />

          <Field label={translate(locale, 'xpanelFiles.directoryPrivacy.authenticationPromptName')} required>
            {({ id }) => (
              <Input
                id={id}
                value={addAuthName}
                onChange={e => setAddAuthName(e.target.value)}
                placeholder={translate(locale, 'xpanelFiles.directoryPrivacy.protectedArea')}
              />
            )}
          </Field>

          <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
            <Field label={translate(locale, 'xpanelFiles.directoryPrivacy.authorizedUsername')} required>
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
            <Field label={translate(locale, 'xpanelFiles.directoryPrivacy.passwordMin8Chars')} required>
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
        description={translate(locale, 'xpanelFiles.directoryPrivacy.managePasswordProtectionHtpasswdUser')}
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
            label={translate(locale, 'xpanelFiles.directoryPrivacy.requirePasswordAuthentication')}
            description={translate(locale, 'xpanelFiles.directoryPrivacy.disablingKeepsHtpasswdUserList')}
          />

          <Field label={translate(locale, 'xpanelFiles.directoryPrivacy.authenticationPromptLabel')} required={editEnabled}>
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
              <span>{translate(locale, 'xpanelFiles.directoryPrivacy.authorizedHtpasswdUsers')}</span>
            </h2>

            {editUsers.length === 0 ? (
              <p className="text-[13px] leading-[20px] text-muted">
                {translate(locale, 'xpanelFiles.directoryPrivacy.noUsersConfiguredYetAdd')}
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
                          ? translate(locale, 'xpanelFiles.common.newPasswordOptional')
                          : translate(locale, 'xpanelFiles.directoryPrivacy.passwordRequired')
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
                              ? translate(locale, 'xpanelFiles.directoryPrivacy.leaveEmptyKeepCurrentPassword')
                              : translate(locale, 'xpanelFiles.directoryPrivacy.minimum8Characters')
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
                {translate(locale, 'xpanelFiles.directoryPrivacy.addHtpasswdUser')}
              </div>
              <Field label={translate(locale, 'xpanelFiles.common.username')}>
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
              <Field label={translate(locale, 'xpanelFiles.common.password')}>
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
                {translate(locale, 'xpanelFiles.directoryPrivacy.addUserList')}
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
        <CodeBlock title={translate(locale, 'xpanelFiles.directoryPrivacy.directoryProtection')} language="Apache" code={previewDir?.directives.join('\n') ?? ''} />
      </Dialog>

      <ConfirmDialog
        reversible={false}
        open={removeTarget !== null}
        onOpenChange={(open) => {
          if (!open) setRemoveTarget(null)
        }}
        title={translate(locale, 'xpanelFiles.directoryPrivacy.removeDirectoryProtection')}
        description={translate(locale, 'xpanelFiles.directoryPrivacy.anyoneOpenFolderWithoutPassword')}
        targetLabel={removeTarget?.path ?? ''}
        confirmLabel={translate(locale, 'xpanelFiles.directoryPrivacy.removeProtection')}
        destructive
        onConfirm={handleConfirmRemove}
      />
    </div>
  )
}
