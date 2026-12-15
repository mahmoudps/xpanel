import { Database, KeyRound, Plus, RefreshCw, RotateCcw, Trash2, UserPlus } from 'lucide-react'
import { useCallback, useEffect, useMemo, useState, type FormEvent } from 'react'
import { ActionMenu } from '../../../components/ActionMenu.tsx'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Card, CardBody, CardHeader } from '../../../components/Card.tsx'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { DataTable, type DataTableColumn } from '../../../components/DataTable.tsx'
import { Dialog } from '../../../components/Dialog.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Field } from '../../../components/Field.tsx'
import { Input } from '../../../components/Input.tsx'
import { LiveReadState } from '../../../components/LiveReadState.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { Select } from '../../../components/Select.tsx'
import { TableSkeleton } from '../../../components/Skeleton.tsx'
import { StatusBadge, type StatusTone } from '../../../components/StatusBadge.tsx'
import { Tabs, type TabItem } from '../../../components/Tabs.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { ApiError } from '../../../lib/api-client.ts'
import { useAuth } from '../../../lib/auth-context.tsx'
import { formatBytes, formatDateTime, formatNumber } from '../../../lib/formatters.ts'
import type { CapabilityState } from '../../../lib/types.ts'
import {
  createPostgresDatabase,
  createPostgresUser,
  deletePostgresUser,
  fetchPostgresWorkspace,
  generateStrongPassword,
  purgePostgresDatabase,
  resetPostgresUserPassword,
  restorePostgresDatabase,
  trashPostgresDatabase,
  validateOwnedSuffix,
} from './api.ts'
import { useDbI18n } from './i18n.ts'
import type {
  PostgresLiveDatabase,
  PostgresSavedDatabase,
  PostgresSavedUser,
  PostgresWorkspaceResponse,
  WorkspacePageProps,
} from './types.ts'

function isLivePostgresDatabase(
  db: PostgresLiveDatabase | PostgresSavedDatabase,
): db is PostgresLiveDatabase {
  return 'sizeBytes' in db && typeof db.sizeBytes === 'number' && !('id' in db)
}

interface PostgresDbTableRow {
  readonly key: string
  readonly saved: PostgresSavedDatabase | null
  readonly name: string
  readonly owner: string
  readonly sizeBytes: number | null
  readonly statusKind: 'active' | 'trashed' | 'pending' | 'server-only'
}

interface PostgresRoleTableRow {
  readonly key: string
  readonly saved: PostgresSavedUser | null
  readonly name: string
  readonly login: boolean | null
  readonly ownedCount: number
  readonly serverOnly: boolean
}

export function PostgreSqlPage({ surface, section, page }: WorkspacePageProps) {
  const { locale, t, tPage, tSection, td } = useDbI18n()
  const { principal } = useAuth()
  const { pushToast } = useToast()

  const username = principal?.username ?? ''
  const pageTitle = tPage(surface, page.id, page.name)
  const sectionTitle = tSection(surface, section.id, section.name)

  const [activeTab, setActiveTab] = useState<'databases' | 'users'>('databases')
  const [loading, setLoading] = useState(true)
  const [refreshing, setRefreshing] = useState(false)
  const [loadError, setLoadError] = useState<{ message: string; unknownOutcome: boolean } | null>(null)
  const [workspace, setWorkspace] = useState<PostgresWorkspaceResponse | null>(null)

  // Create Database
  const [createDbOpen, setCreateDbOpen] = useState(false)
  const [dbSuffix, setDbSuffix] = useState('')
  const [dbOwner, setDbOwner] = useState('')
  const [dbError, setDbError] = useState<string | null>(null)
  const [dbSaving, setDbSaving] = useState(false)

  // Create Role
  const [createRoleOpen, setCreateRoleOpen] = useState(false)
  const [roleSuffix, setRoleSuffix] = useState('')
  const [rolePassword, setRolePassword] = useState('')
  const [roleError, setRoleError] = useState<string | null>(null)
  const [roleSaving, setRoleSaving] = useState(false)

  // Reset Password
  const [passwordTarget, setPasswordTarget] = useState<PostgresSavedUser | null>(null)
  const [nextPassword, setNextPassword] = useState('')
  const [passwordError, setPasswordError] = useState<string | null>(null)
  const [passwordSaving, setPasswordSaving] = useState(false)

  // Confirm Dialogs
  const [trashTarget, setTrashTarget] = useState<PostgresSavedDatabase | null>(null)
  const [restoreTarget, setRestoreTarget] = useState<PostgresSavedDatabase | null>(null)
  const [purgeTarget, setPurgeTarget] = useState<PostgresSavedDatabase | null>(null)
  const [deleteRoleTarget, setDeleteRoleTarget] = useState<PostgresSavedUser | null>(null)

  const loadWorkspace = useCallback(async (isInitial = false) => {
    if (isInitial) setLoading(true)
    else setRefreshing(true)
    setLoadError(null)
    try {
      const data = await fetchPostgresWorkspace()
      setWorkspace(data)
      const usersList = data.saved?.users ?? data.users ?? []
      if (usersList[0] && !dbOwner) {
        setDbOwner(usersList[0].name)
      }
    } catch (err) {
      setLoadError({
        message: err instanceof ApiError ? err.message : t('states.errorDefaultBody'),
        unknownOutcome: err instanceof ApiError ? err.unknownOutcome : false,
      })
    } finally {
      setLoading(false)
      setRefreshing(false)
    }
  }, [dbOwner, t])

  useEffect(() => {
    void loadWorkspace(true)
  }, [loadWorkspace])

  const canManage = workspace?.provisioning
    ? workspace.provisioning === 'available'
    : Boolean(workspace && (workspace.state === undefined || workspace.state === 'read'))

  const capabilityState: CapabilityState = useMemo(() => {
    if (!workspace) return loadError ? 'unavailable' : (page.disposition ?? 'verified')
    if (workspace.state === 'read' || workspace.state === undefined) return 'verified'
    if (workspace.state === 'not-installed' || workspace.state === 'stopped') return 'host-gated'
    return 'unavailable'
  }, [workspace, loadError, page.disposition])

  const serverStateLabel = useMemo(() => {
    if (!workspace) return td('pg.serverUnavailable')
    if (workspace.state === 'read' || workspace.state === undefined) return td('pg.serverRunning')
    if (workspace.state === 'stopped') return td('pg.serverStopped')
    if (workspace.state === 'not-installed') return td('pg.serverNotInstalled')
    return td('pg.serverUnavailable')
  }, [workspace, td])

  const savedUsers = useMemo<readonly PostgresSavedUser[]>(
    () => workspace?.saved?.users ?? workspace?.users ?? [],
    [workspace],
  )

  const dbRows = useMemo<PostgresDbTableRow[]>(() => {
    if (!workspace) return []
    const rawDatabases = workspace.databases ?? []
    const liveDatabases = workspace.saved ? rawDatabases.filter(isLivePostgresDatabase) : []
    const savedDatabases = workspace.saved?.databases
      ?? rawDatabases.filter((d): d is PostgresSavedDatabase => 'id' in d && typeof d.id === 'string')

    const liveByName = new Map(liveDatabases.map(d => [d.name, d]))
    const rows: PostgresDbTableRow[] = savedDatabases.map((saved) => {
      const live = liveByName.get(saved.name)
      const statusKind = saved.trashedAt
        ? 'trashed'
        : live || !workspace.saved
          ? 'active'
          : 'pending'
      return {
        key: saved.id,
        saved,
        name: saved.name,
        owner: saved.owner ?? '—',
        sizeBytes: live ? live.sizeBytes : null,
        statusKind,
      }
    })
    for (const live of liveDatabases) {
      if (!savedDatabases.some(s => s.name === live.name)) {
        rows.push({
          key: `live:${live.name}`,
          saved: null,
          name: live.name,
          owner: live.owner,
          sizeBytes: live.sizeBytes,
          statusKind: 'server-only',
        })
      }
    }
    return rows
  }, [workspace])

  const roleRows = useMemo<PostgresRoleTableRow[]>(() => {
    if (!workspace) return []
    const rawDatabases = workspace.databases ?? []
    const liveDatabases = workspace.saved ? rawDatabases.filter(isLivePostgresDatabase) : []
    const savedDatabases = workspace.saved?.databases
      ?? rawDatabases.filter((d): d is PostgresSavedDatabase => 'id' in d && typeof d.id === 'string')
    const liveRoles = workspace.roles ?? []

    const liveByName = new Map(liveRoles.map(r => [r.name, r]))
    const rows: PostgresRoleTableRow[] = savedUsers.map((saved) => {
      const live = liveByName.get(saved.name)
      const ownedCount = savedDatabases.filter(d => d.owner === saved.name).length
      return {
        key: saved.id,
        saved,
        name: saved.name,
        login: live ? live.login : null,
        ownedCount,
        serverOnly: false,
      }
    })
    for (const live of liveRoles) {
      if (!savedUsers.some(u => u.name === live.name)) {
        rows.push({
          key: `live:${live.name}`,
          saved: null,
          name: live.name,
          login: live.login,
          ownedCount: liveDatabases.filter(d => d.owner === live.name).length,
          serverOnly: true,
        })
      }
    }
    return rows
  }, [workspace, savedUsers])

  const resolvedUsername = workspace?.context?.username ?? username

  const handleCreateDatabase = async (e: FormEvent) => {
    e.preventDefault()
    if (dbSaving || !canManage) return
    if (validateOwnedSuffix(resolvedUsername, dbSuffix, 'postgresql', false)) {
      setDbError(td('mariadb.invalidName'))
      return
    }
    if (!dbOwner) {
      setDbError(td('pg.noRolesHint'))
      return
    }
    const fullName = `${resolvedUsername}_${dbSuffix.trim().toLowerCase()}`
    setDbSaving(true)
    setDbError(null)
    try {
      await createPostgresDatabase(fullName, dbOwner)
      pushToast({ title: td('pg.dbCreated', { name: fullName }), tone: 'ok' })
      setCreateDbOpen(false)
      setDbSuffix('')
      await loadWorkspace(false)
    } catch (err) {
      setDbError(err instanceof ApiError ? err.message : t('states.errorDefaultBody'))
    } finally {
      setDbSaving(false)
    }
  }

  const handleCreateRole = async (e: FormEvent) => {
    e.preventDefault()
    if (roleSaving || !canManage) return
    const clean = roleSuffix.trim().toLowerCase()
    const suffixOnly = clean.startsWith(`${resolvedUsername}_`) ? clean.slice(resolvedUsername.length + 1) : clean
    if (validateOwnedSuffix(resolvedUsername, suffixOnly, 'postgresql', true)) {
      setRoleError(td('mariadb.invalidName'))
      return
    }
    if (rolePassword.length < 8 || rolePassword.length > 256) {
      setRoleError(t('auth.passwordMinLength'))
      return
    }
    const fullName = `${resolvedUsername}_${suffixOnly}`
    setRoleSaving(true)
    setRoleError(null)
    const secret = rolePassword
    try {
      await createPostgresUser(fullName, secret)
      setRolePassword('')
      pushToast({ title: td('pg.roleCreated', { name: fullName }), tone: 'ok' })
      setCreateRoleOpen(false)
      setRoleSuffix('')
      setDbOwner(prev => prev || fullName)
      await loadWorkspace(false)
    } catch (err) {
      setRoleError(err instanceof ApiError ? err.message : t('states.errorDefaultBody'))
    } finally {
      setRoleSaving(false)
    }
  }

  const handlePasswordSubmit = async (e: FormEvent) => {
    e.preventDefault()
    if (!passwordTarget || passwordSaving || !canManage) return
    if (nextPassword.length < 8 || nextPassword.length > 256) {
      setPasswordError(t('auth.passwordMinLength'))
      return
    }
    setPasswordSaving(true)
    setPasswordError(null)
    const secret = nextPassword
    try {
      await resetPostgresUserPassword(passwordTarget.id, secret)
      setNextPassword('')
      pushToast({ title: td('pg.passwordUpdated', { name: passwordTarget.name }), tone: 'ok' })
      setPasswordTarget(null)
    } catch (err) {
      setPasswordError(err instanceof ApiError ? err.message : t('states.errorDefaultBody'))
    } finally {
      setPasswordSaving(false)
    }
  }

  const dbColumns = useMemo<DataTableColumn<PostgresDbTableRow>[]>(() => [
    {
      id: 'name',
      header: td('common.database'),
      sortValue: row => row.name,
      mobileRole: 'primary',
      cell: row => (
        <span className="font-mono font-medium text-text">
          <Bdi>{row.name}</Bdi>
        </span>
      ),
    },
    {
      id: 'owner',
      header: td('common.owner'),
      sortValue: row => row.owner,
      mobileRole: 'secondary',
      cell: row => (
        <span className="font-mono text-text-2">
          <Bdi>{row.owner}</Bdi>
        </span>
      ),
    },
    {
      id: 'size',
      header: td('common.size'),
      numeric: true,
      sortValue: row => row.sizeBytes ?? -1,
      mobileRole: 'metric',
      cell: row => (
        <span className="tabular-nums text-text-2">
          {row.sizeBytes === null ? '—' : formatBytes(row.sizeBytes, locale)}
        </span>
      ),
    },
    {
      id: 'status',
      header: td('common.status'),
      cell: (row) => {
        const tone: StatusTone = row.statusKind === 'active'
          ? 'ok'
          : row.statusKind === 'trashed'
            ? 'warn'
            : row.statusKind === 'pending'
              ? 'info'
              : 'neutral'
        const label = row.statusKind === 'active'
          ? td('common.active')
          : row.statusKind === 'trashed'
            ? td('common.trashed')
            : row.statusKind === 'pending'
              ? td('pg.pendingSync')
              : td('pg.unsavedOnServer')
        return <StatusBadge tone={tone} label={label} />
      },
    },
    {
      id: 'actions',
      header: td('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: (row) => {
        if (!row.saved) return <span className="text-muted text-[13px]">—</span>
        const saved = row.saved
        if (saved.trashedAt) {
          return (
            <div className="inline-flex items-center justify-end gap-2">
              <Button
                variant="secondary"
                size="sm"
                leadingIcon={<RotateCcw className="size-3.5" />}
                disabled={!canManage}
                onClick={() => setRestoreTarget(saved)}
              >
                {td('mariadb.restore')}
              </Button>
              <Button
                variant="danger"
                size="sm"
                leadingIcon={<Trash2 className="size-3.5" />}
                disabled={!canManage}
                onClick={() => setPurgeTarget(saved)}
              >
                {td('mariadb.purge')}
              </Button>
            </div>
          )
        }
        return (
          <Button
            variant="secondary"
            size="sm"
            leadingIcon={<Trash2 className="size-3.5" />}
            disabled={!canManage}
            onClick={() => setTrashTarget(saved)}
          >
            {td('mariadb.moveToTrash')}
          </Button>
        )
      },
    },
  ], [canManage, locale, td])

  const roleColumns = useMemo<DataTableColumn<PostgresRoleTableRow>[]>(() => [
    {
      id: 'name',
      header: td('common.user'),
      sortValue: row => row.name,
      mobileRole: 'primary',
      cell: row => (
        <span className="font-mono font-medium text-text">
          <Bdi>{row.name}</Bdi>
        </span>
      ),
    },
    {
      id: 'login',
      header: td('pg.canLogin'),
      mobileRole: 'secondary',
      cell: (row) => {
        if (row.login === null) {
          return <StatusBadge tone="info" label={td('pg.pendingSync')} />
        }
        return row.login
          ? <StatusBadge tone="ok" label={t('common.yes')} />
          : <StatusBadge tone="neutral" label={t('common.no')} />
      },
    },
    {
      id: 'owned',
      header: td('pg.ownedCount'),
      numeric: true,
      sortValue: row => row.ownedCount,
      mobileRole: 'metric',
      cell: row => <span className="tabular-nums">{formatNumber(row.ownedCount, locale)}</span>,
    },
    {
      id: 'actions',
      header: td('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: (row) => {
        if (!row.saved) {
          return <StatusBadge tone="neutral" label={td('pg.unsavedOnServer')} />
        }
        const saved = row.saved
        return (
          <div className="inline-flex items-center justify-end gap-2">
            <Button
              variant="secondary"
              size="sm"
              leadingIcon={<KeyRound className="size-3.5" />}
              disabled={!canManage}
              onClick={() => {
                setNextPassword('')
                setPasswordError(null)
                setPasswordTarget(saved)
              }}
            >
              {td('mariadb.resetPassword')}
            </Button>
            <ActionMenu
              label={saved.name}
              items={[
                {
                  id: 'delete-role',
                  label: t('common.delete'),
                  icon: <Trash2 className="size-4" />,
                  destructive: true,
                  disabled: !canManage,
                  onSelect: () => setDeleteRoleTarget(saved),
                },
              ]}
            />
          </div>
        )
      },
    },
  ], [canManage, locale, t, td])

  const quotaDisplay = useMemo(() => {
    if (!workspace) return '—'
    const limit = workspace.saved?.limit
    if (!limit) {
      const activeCount = dbRows.filter(r => r.statusKind !== 'trashed').length
      return formatNumber(activeCount, locale)
    }
    if (limit.max === null) return td('common.unlimited', { used: formatNumber(limit.used, locale) })
    return td('common.quotaUsed', { used: formatNumber(limit.used, locale), max: formatNumber(limit.max, locale) })
  }, [workspace, dbRows, locale, td])

  const tabItems: TabItem[] = [
    {
      value: 'databases',
      label: `${td('tabs.pgDatabases')} (${formatNumber(dbRows.length, locale)})`,
      content: (
        <div className="space-y-6">
          <DataTable
            rows={dbRows}
            columns={dbColumns}
            getRowId={row => row.key}
            getRowLabel={row => row.name}
            searchPlaceholder={td('common.searchDatabases')}
            searchMatcher={(row, q) =>
              row.name.toLowerCase().includes(q) || row.owner.toLowerCase().includes(q)
            }
            emptyTitle={td('pg.noDatabasesTitle')}
            emptyDescription={td('pg.noDatabasesDesc')}
            emptyAction={
              savedUsers.length > 0 ? (
                <Button
                  variant="primary"
                  size="sm"
                  leadingIcon={<Plus className="size-4" />}
                  disabled={!canManage}
                  onClick={() => {
                    setDbError(null)
                    setCreateDbOpen(true)
                  }}
                >
                  {td('pg.createDb')}
                </Button>
              ) : (
                <Button
                  variant="primary"
                  size="sm"
                  leadingIcon={<UserPlus className="size-4" />}
                  disabled={!canManage}
                  onClick={() => {
                    setRoleError(null)
                    setCreateRoleOpen(true)
                  }}
                >
                  {td('pg.createRole')}
                </Button>
              )
            }
          />

          <Card>
            <CardHeader title={td('common.status')} />
            <CardBody>
              <div className="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-4 gap-4">
                <div>
                  <div className="text-[13px] text-muted">{td('common.status')}</div>
                  <div className="mt-1">
                    <StatusBadge
                      tone={workspace?.state === 'read' || workspace?.state === undefined ? 'ok' : workspace?.state === 'unavailable' ? 'neutral' : 'warn'}
                      label={serverStateLabel}
                    />
                  </div>
                </div>
                <div>
                  <div className="text-[13px] text-muted">{td('common.version')}</div>
                  <div className="mt-1 font-mono text-[14px] text-text">
                    <Bdi>{workspace?.version ?? '—'}</Bdi>
                  </div>
                </div>
                <div>
                  <div className="text-[13px] text-muted">{td('common.quota')}</div>
                  <div className="mt-1 text-[14px] font-medium text-text tabular-nums">{quotaDisplay}</div>
                </div>
                <div>
                  <div className="text-[13px] text-muted">{td('common.observedAt')}</div>
                  <div className="mt-1 text-[14px] text-text-2 tabular-nums">
                    <Bdi>{formatDateTime(workspace?.observedAt, locale)}</Bdi>
                  </div>
                </div>
              </div>
            </CardBody>
          </Card>
        </div>
      ),
    },
    {
      value: 'users',
      label: `${td('tabs.pgUsers')} (${formatNumber(roleRows.length, locale)})`,
      content: (
        <DataTable
          rows={roleRows}
          columns={roleColumns}
          getRowId={row => row.key}
          getRowLabel={row => row.name}
          searchPlaceholder={td('common.searchUsers')}
          searchMatcher={(row, q) => row.name.toLowerCase().includes(q)}
          toolbarExtra={
            <Button
              variant="primary"
              size="sm"
              leadingIcon={<UserPlus className="size-4" />}
              disabled={!canManage}
              onClick={() => {
                setRoleError(null)
                setCreateRoleOpen(true)
              }}
            >
              {td('pg.createRole')}
            </Button>
          }
          emptyTitle={td('pg.noRolesTitle')}
          emptyDescription={td('pg.noRolesDesc')}
          emptyAction={
            <Button
              variant="primary"
              size="sm"
              leadingIcon={<UserPlus className="size-4" />}
              disabled={!canManage}
              onClick={() => {
                setRoleError(null)
                setCreateRoleOpen(true)
              }}
            >
              {td('pg.createRole')}
            </Button>
          }
        />
      ),
    },
  ]

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={[{ label: sectionTitle }, { label: pageTitle }]}
        statusPill={<LiveReadState state={capabilityState} />}
        primaryAction={{
          label: td('pg.createDb'),
          icon: <Database className="size-4" />,
          disabled: !canManage || savedUsers.length === 0,
          onClick: () => {
            setDbError(null)
            if (!dbOwner && savedUsers[0]) setDbOwner(savedUsers[0].name)
            setCreateDbOpen(true)
          },
        }}
        secondaryActions={[
          {
            id: 'create-role',
            label: td('pg.createRole'),
            icon: <UserPlus className="size-4" />,
            disabled: !canManage,
            onSelect: () => {
              setRoleError(null)
              setCreateRoleOpen(true)
            },
          },
          {
            id: 'refresh',
            label: t('common.refresh'),
            icon: <RefreshCw className="size-4" />,
            disabled: refreshing,
            onSelect: () => { void loadWorkspace(false) },
          },
        ]}
      />

      {loadError && (
        <ErrorState
          message={loadError.message}
          unknownOutcome={loadError.unknownOutcome}
          onRetry={() => { void loadWorkspace(true) }}
        />
      )}

      {!loading && workspace && !canManage && (
        <ErrorState
          unknownOutcome
          title={serverStateLabel}
          message={td('pg.hostUnavailableBanner', { state: serverStateLabel })}
          onRetry={() => { void loadWorkspace(false) }}
        />
      )}

      {loading ? (
        <TableSkeleton rows={5} columns={4} />
      ) : (
        <Tabs items={tabItems} value={activeTab} onValueChange={v => setActiveTab(v as typeof activeTab)} />
      )}

      {/* Create PostgreSQL Database */}
      <Dialog
        open={createDbOpen}
        onOpenChange={(open) => {
          if (!dbSaving) setCreateDbOpen(open)
        }}
        title={td('pg.createDb')}
        description={td('pg.createDbDesc')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setCreateDbOpen(false)} disabled={dbSaving}>
              {t('common.cancel')}
            </Button>
            <Button type="submit" form="pg-create-db-form" variant="primary" loading={dbSaving} disabled={dbSaving}>
              {t('common.create')}
            </Button>
          </>
        }
      >
        <form id="pg-create-db-form" className="ds-form" onSubmit={(e) => { void handleCreateDatabase(e) }} noValidate>
          {dbError && <ErrorState message={dbError} />}
          <Field label={td('mariadb.dbSuffixLabel')} required>
            {({ id, invalid }) => (
              <div className="flex items-center gap-2">
                <span className="rounded-control border border-line bg-subtle px-3 py-2 font-mono text-[14px] leading-[22px] text-text-2 shrink-0">
                  <Bdi>{`${resolvedUsername}_`}</Bdi>
                </span>
                <Input
                  id={id}
                  value={dbSuffix}
                  onChange={e => setDbSuffix(e.target.value)}
                  placeholder={td('mariadb.dbSuffixPlaceholder')}
                  aria-invalid={invalid || undefined}
                  technicalLtr
                  maxLength={63}
                  autoFocus
                  required
                />
              </div>
            )}
          </Field>

          <Field label={td('pg.ownerLabel')} required>
            {({ id }) => (
              <Select
                id={id}
                value={dbOwner}
                onValueChange={setDbOwner}
                options={savedUsers.map(u => ({ value: u.name, label: u.name }))}
                placeholder={td('mariadb.selectUserPrompt')}
              />
            )}
          </Field>
        </form>
      </Dialog>

      {/* Create PostgreSQL Role */}
      <Dialog
        open={createRoleOpen}
        onOpenChange={(open) => {
          if (!roleSaving) {
            setCreateRoleOpen(open)
            if (!open) setRolePassword('')
          }
        }}
        title={td('pg.createRole')}
        description={td('pg.createRoleDesc')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setCreateRoleOpen(false)} disabled={roleSaving}>
              {t('common.cancel')}
            </Button>
            <Button type="submit" form="pg-create-role-form" variant="primary" loading={roleSaving} disabled={roleSaving}>
              {t('common.create')}
            </Button>
          </>
        }
      >
        <form id="pg-create-role-form" className="ds-form" onSubmit={(e) => { void handleCreateRole(e) }} noValidate>
          {roleError && <ErrorState message={roleError} />}
          <Field
            label={td('pg.roleSuffixLabel')}
            required
            hint={td('pg.roleHint', { name: `${resolvedUsername}_${roleSuffix.trim().toLowerCase()}` })}
          >
            {({ id, describedBy, invalid }) => (
              <div className="flex items-center gap-2">
                <span className="rounded-control border border-line bg-subtle px-3 py-2 font-mono text-[14px] leading-[22px] text-text-2 shrink-0">
                  <Bdi>{`${resolvedUsername}_`}</Bdi>
                </span>
                <Input
                  id={id}
                  value={roleSuffix}
                  onChange={e => setRoleSuffix(e.target.value)}
                  placeholder={td('mariadb.userNamePlaceholder')}
                  aria-describedby={describedBy}
                  aria-invalid={invalid || undefined}
                  technicalLtr
                  maxLength={32}
                  autoFocus
                  required
                />
              </div>
            )}
          </Field>

          <Field label={td('common.password')} required hint={td('mariadb.passwordHint')}>
            {({ id, describedBy, invalid }) => (
              <div className="space-y-2">
                <Input
                  id={id}
                  type="password"
                  autoComplete="new-password"
                  value={rolePassword}
                  onChange={e => setRolePassword(e.target.value)}
                  aria-describedby={describedBy}
                  aria-invalid={invalid || undefined}
                  technicalLtr
                  allowPasswordToggle
                  minLength={8}
                  maxLength={256}
                  required
                />
                <Button
                  type="button"
                  variant="secondary"
                  size="sm"
                  onClick={() => setRolePassword(generateStrongPassword())}
                >
                  {td('common.generate')}
                </Button>
              </div>
            )}
          </Field>
        </form>
      </Dialog>

      {/* Reset Role Password */}
      <Dialog
        open={passwordTarget !== null}
        onOpenChange={(open) => {
          if (!passwordSaving && !open) {
            setPasswordTarget(null)
            setNextPassword('')
          }
        }}
        title={td('pg.resetPasswordTitle')}
        description={passwordTarget ? td('pg.resetPasswordDesc', { name: passwordTarget.name }) : undefined}
        footer={
          <>
            <Button variant="secondary" onClick={() => setPasswordTarget(null)} disabled={passwordSaving}>
              {t('common.cancel')}
            </Button>
            <Button type="submit" form="pg-password-form" variant="primary" loading={passwordSaving} disabled={passwordSaving}>
              {t('common.save')}
            </Button>
          </>
        }
      >
        <form id="pg-password-form" className="ds-form" onSubmit={(e) => { void handlePasswordSubmit(e) }} noValidate>
          {passwordError && <ErrorState message={passwordError} />}
          <Field label={td('common.newPassword')} required hint={td('mariadb.passwordHint')}>
            {({ id, describedBy, invalid }) => (
              <div className="space-y-2">
                <Input
                  id={id}
                  type="password"
                  autoComplete="new-password"
                  value={nextPassword}
                  onChange={e => setNextPassword(e.target.value)}
                  aria-describedby={describedBy}
                  aria-invalid={invalid || undefined}
                  technicalLtr
                  allowPasswordToggle
                  minLength={8}
                  maxLength={256}
                  autoFocus
                  required
                />
                <Button
                  type="button"
                  variant="secondary"
                  size="sm"
                  onClick={() => setNextPassword(generateStrongPassword())}
                >
                  {td('common.generate')}
                </Button>
              </div>
            )}
          </Field>
        </form>
      </Dialog>

      {/* Trash Confirm */}
      <ConfirmDialog
        open={trashTarget !== null}
        onOpenChange={(open) => { if (!open) setTrashTarget(null) }}
        title={td('pg.trashTitle')}
        description={trashTarget ? td('pg.trashDesc', { name: trashTarget.name }) : ''}
        targetLabel={trashTarget?.name}
        confirmLabel={td('mariadb.moveToTrash')}
        destructive
        onConfirm={async () => {
          if (!trashTarget) return
          await trashPostgresDatabase(trashTarget.id, trashTarget.trashedAt, trashTarget.name)
          pushToast({ title: td('pg.trashed', { name: trashTarget.name }), tone: 'ok' })
          await loadWorkspace(false)
        }}
      />

      {/* Restore Confirm */}
      <ConfirmDialog
        open={restoreTarget !== null}
        onOpenChange={(open) => { if (!open) setRestoreTarget(null) }}
        title={td('pg.restoreTitle')}
        description={restoreTarget ? td('pg.restoreDesc', { name: restoreTarget.name }) : ''}
        targetLabel={restoreTarget?.name}
        confirmLabel={td('mariadb.restore')}
        onConfirm={async () => {
          if (!restoreTarget?.trashedAt) return
          await restorePostgresDatabase(restoreTarget.id, restoreTarget.trashedAt, restoreTarget.name)
          pushToast({ title: td('pg.restored', { name: restoreTarget.name }), tone: 'ok' })
          await loadWorkspace(false)
        }}
      />

      {/* Purge Confirm */}
      <ConfirmDialog
        open={purgeTarget !== null}
        onOpenChange={(open) => { if (!open) setPurgeTarget(null) }}
        title={td('pg.purgeTitle')}
        description={purgeTarget ? td('pg.purgeDesc', { name: purgeTarget.name }) : ''}
        targetLabel={purgeTarget?.name}
        requireTypedTarget
        confirmLabel={td('mariadb.purge')}
        destructive
        onConfirm={async () => {
          if (!purgeTarget) return
          await purgePostgresDatabase(purgeTarget.id, purgeTarget.name)
          pushToast({ title: td('pg.purged', { name: purgeTarget.name }), tone: 'ok' })
          await loadWorkspace(false)
        }}
      />

      {/* Delete Role Confirm */}
      <ConfirmDialog
        open={deleteRoleTarget !== null}
        onOpenChange={(open) => { if (!open) setDeleteRoleTarget(null) }}
        title={td('pg.deleteRoleTitle')}
        description={deleteRoleTarget ? td('pg.deleteRoleDesc', { name: deleteRoleTarget.name }) : ''}
        targetLabel={deleteRoleTarget?.name}
        requireTypedTarget
        confirmLabel={t('common.delete')}
        destructive
        onConfirm={async () => {
          if (!deleteRoleTarget) return
          await deletePostgresUser(deleteRoleTarget.id, deleteRoleTarget.name)
          pushToast({ title: td('pg.roleDeleted', { name: deleteRoleTarget.name }), tone: 'ok' })
          await loadWorkspace(false)
        }}
      />
    </div>
  )
}

export default PostgreSqlPage
