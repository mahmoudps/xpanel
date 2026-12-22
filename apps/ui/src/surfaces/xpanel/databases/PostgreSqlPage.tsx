import { Database, KeyRound, Plus, RefreshCw, RotateCcw, Trash2, UserPlus } from 'lucide-react'
import { useCallback, useMemo, useState, type FormEvent } from 'react'
import { ActionMenu } from '../../../components/ActionMenu.tsx'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Form } from '../../../components/Form.tsx'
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
import { useLiveResource } from '../../../lib/live-resource.ts'
import type { CapabilityState } from '../../../lib/types.ts'
import {
  createPostgresDatabase,
  createPostgresUser,
  deletePostgresUser,
  fetchPostgresWorkspace,
  purgePostgresDatabase,
  resetPostgresUserPassword,
  restorePostgresDatabase,
  trashPostgresDatabase,
  validateOwnedSuffix,
} from './api.ts'
import type {
  PostgresLiveDatabase,
  PostgresSavedDatabase,
  PostgresSavedUser,
  WorkspacePageProps,
} from './types.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import './messages.ts'

function isLivePostgresDatabase(
  db: PostgresLiveDatabase | PostgresSavedDatabase,
): db is PostgresLiveDatabase {
  return 'sizeBytes' in db && !('id' in db)
}

interface PostgresDbTableRow {
  readonly key: string
  readonly saved: PostgresSavedDatabase | null
  readonly name: string
  readonly owner: string
  readonly sizeBytes: number | null
  /** The server reported this database, so a missing size is unmeasured rather than not applicable. */
  readonly onServer: boolean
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
  const { locale, t, tPage, tSection } = useI18n()
  const { principal } = useAuth()
  const { pushToast } = useToast()

  const username = principal?.username ?? ''
  const pageTitle = tPage(surface, page.id, page.name)
  const sectionTitle = tSection(surface, section.id, section.name)

  const [activeTab, setActiveTab] = useState<'databases' | 'users'>('databases')
  const {
    data: workspace,
    loading,
    error: workspaceError,
    reload: loadWorkspace,
  } = useLiveResource(() => fetchPostgresWorkspace())
  const loadError = useMemo(
    () =>
      workspaceError
        ? {
            message: workspaceError instanceof ApiError ? workspaceError.message : t('states.errorDefaultBody'),
            unknownOutcome: workspaceError instanceof ApiError ? workspaceError.unknownOutcome : false,
          }
        : null,
    [workspaceError, t],
  )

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
  const [restoringId, setRestoringId] = useState<string | null>(null)
  const [purgeTarget, setPurgeTarget] = useState<PostgresSavedDatabase | null>(null)
  const [deleteRoleTarget, setDeleteRoleTarget] = useState<PostgresSavedUser | null>(null)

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
    if (!workspace) return t('xpanelDatabases.pg.serverUnavailable')
    if (workspace.state === 'read' || workspace.state === undefined) return t('xpanelDatabases.pg.serverRunning')
    if (workspace.state === 'stopped') return t('xpanelDatabases.pg.serverStopped')
    if (workspace.state === 'not-installed') return t('xpanelDatabases.pg.serverNotInstalled')
    return t('xpanelDatabases.pg.serverUnavailable')
  }, [workspace, t])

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
        onServer: Boolean(live),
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
          onServer: true,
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
      setDbError(t('xpanelDatabases.mariadb.invalidName'))
      return
    }
    if (!dbOwner) {
      setDbError(t('xpanelDatabases.pg.noRolesHint'))
      return
    }
    const fullName = `${resolvedUsername}_${dbSuffix.trim().toLowerCase()}`
    setDbSaving(true)
    setDbError(null)
    try {
      await createPostgresDatabase(fullName, dbOwner)
      pushToast({ title: t('xpanelDatabases.pg.dbCreated', { name: fullName }), tone: 'ok' })
      setCreateDbOpen(false)
      setDbSuffix('')
      await loadWorkspace()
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
      setRoleError(t('xpanelDatabases.mariadb.invalidName'))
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
      pushToast({ title: t('xpanelDatabases.pg.roleCreated', { name: fullName }), tone: 'ok' })
      setCreateRoleOpen(false)
      setRoleSuffix('')
      setDbOwner(prev => prev || fullName)
      await loadWorkspace()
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
      pushToast({ title: t('xpanelDatabases.pg.passwordUpdated', { name: passwordTarget.name }), tone: 'ok' })
      setPasswordTarget(null)
    } catch (err) {
      setPasswordError(err instanceof ApiError ? err.message : t('states.errorDefaultBody'))
    } finally {
      setPasswordSaving(false)
    }
  }

  const handleRestore = useCallback(async (db: PostgresSavedDatabase) => {
    if (!db.trashedAt) return
    setRestoringId(db.id)
    try {
      await restorePostgresDatabase(db.id, db.trashedAt)
      pushToast({ title: t('xpanelDatabases.pg.restored', { name: db.name }), tone: 'ok' })
      await loadWorkspace()
    } catch (err) {
      pushToast({
        title: t('xpanelDatabases.mariadb.restore'),
        description: err instanceof ApiError ? err.message : t('states.errorDefaultBody'),
        tone: 'bad',
      })
    } finally {
      setRestoringId(null)
    }
  }, [loadWorkspace, pushToast, t])

  const dbColumns = useMemo<DataTableColumn<PostgresDbTableRow>[]>(() => [
    {
      id: 'name',
      header: t('xpanelDatabases.common.database'),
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
      header: t('xpanelDatabases.common.owner'),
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
      header: t('xpanelDatabases.common.size'),
      numeric: true,
      sortValue: row => row.sizeBytes ?? -1,
      mobileRole: 'metric',
      cell: row => (
        <span className="tabular-nums text-text-2">
          {row.sizeBytes !== null ? formatBytes(row.sizeBytes, locale) : row.onServer ? t('states.notMeasured') : '—'}
        </span>
      ),
    },
    {
      id: 'status',
      header: t('xpanelDatabases.common.status'),
      cell: (row) => {
        const tone: StatusTone = row.statusKind === 'active'
          ? 'ok'
          : row.statusKind === 'trashed'
            ? 'warn'
            : row.statusKind === 'pending'
              ? 'info'
              : 'neutral'
        const label = row.statusKind === 'active'
          ? t('xpanelDatabases.common.active')
          : row.statusKind === 'trashed'
            ? t('xpanelDatabases.common.trashed')
            : row.statusKind === 'pending'
              ? t('xpanelDatabases.pg.pendingSync')
              : t('xpanelDatabases.pg.unsavedOnServer')
        return <StatusBadge tone={tone} label={label} />
      },
    },
    {
      id: 'actions',
      header: t('xpanelDatabases.common.actions'),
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
                loading={restoringId === saved.id}
                disabled={!canManage || restoringId !== null}
                onClick={() => { void handleRestore(saved) }}
              >
                {t('xpanelDatabases.mariadb.restore')}
              </Button>
              <Button
                variant="danger"
                size="sm"
                leadingIcon={<Trash2 className="size-3.5" />}
                disabled={!canManage}
                onClick={() => setPurgeTarget(saved)}
              >
                {t('xpanelDatabases.mariadb.purge')}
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
            {t('xpanelDatabases.mariadb.moveToTrash')}
          </Button>
        )
      },
    },
  ], [canManage, handleRestore, locale, restoringId, t])

  const roleColumns = useMemo<DataTableColumn<PostgresRoleTableRow>[]>(() => [
    {
      id: 'name',
      header: t('xpanelDatabases.common.user'),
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
      header: t('xpanelDatabases.pg.canLogin'),
      mobileRole: 'secondary',
      cell: (row) => {
        if (row.login === null) {
          return <StatusBadge tone="info" label={t('xpanelDatabases.pg.pendingSync')} />
        }
        return row.login
          ? <StatusBadge tone="ok" label={t('common.yes')} />
          : <StatusBadge tone="neutral" label={t('common.no')} />
      },
    },
    {
      id: 'owned',
      header: t('xpanelDatabases.pg.ownedCount'),
      numeric: true,
      sortValue: row => row.ownedCount,
      mobileRole: 'metric',
      cell: row => <span className="tabular-nums">{formatNumber(row.ownedCount, locale)}</span>,
    },
    {
      id: 'actions',
      header: t('xpanelDatabases.common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: (row) => {
        if (!row.saved) {
          return <StatusBadge tone="neutral" label={t('xpanelDatabases.pg.unsavedOnServer')} />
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
              {t('xpanelDatabases.mariadb.resetPassword')}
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
  ], [canManage, locale, t])

  const quotaDisplay = useMemo(() => {
    if (!workspace) return '—'
    const limit = workspace.saved?.limit
    if (!limit) {
      const activeCount = dbRows.filter(r => r.statusKind !== 'trashed').length
      return formatNumber(activeCount, locale)
    }
    if (limit.max === null) return t('xpanelDatabases.common.unlimited', { used: formatNumber(limit.used, locale) })
    return t('xpanelDatabases.common.quotaUsed', { used: formatNumber(limit.used, locale), max: formatNumber(limit.max, locale) })
  }, [workspace, dbRows, locale, t])

  const tabItems: TabItem[] = [
    {
      value: 'databases',
      label: `${t('xpanelDatabases.tabs.pgDatabases')} (${formatNumber(dbRows.length, locale)})`,
      content: (
        <div className="space-y-6">
          <DataTable
            rows={dbRows}
            columns={dbColumns}
            getRowId={row => row.key}
            getRowLabel={row => row.name}
            searchPlaceholder={t('xpanelDatabases.common.searchDatabases')}
            searchMatcher={(row, q) =>
              row.name.toLowerCase().includes(q) || row.owner.toLowerCase().includes(q)
            }
            emptyTitle={t('xpanelDatabases.pg.noDatabasesTitle')}
            emptyDescription={t('xpanelDatabases.pg.noDatabasesDesc')}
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
                  {t('xpanelDatabases.pg.createDb')}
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
                  {t('xpanelDatabases.pg.createRole')}
                </Button>
              )
            }
          />

          <Card>
            <CardHeader title={t('xpanelDatabases.common.status')} />
            <CardBody>
              <div className="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-4 gap-4">
                <div>
                  <div className="text-[13px] text-muted">{t('xpanelDatabases.common.status')}</div>
                  <div className="mt-1">
                    <StatusBadge
                      tone={workspace?.state === 'read' || workspace?.state === undefined ? 'ok' : workspace?.state === 'unavailable' ? 'neutral' : 'warn'}
                      label={serverStateLabel}
                    />
                  </div>
                </div>
                <div>
                  <div className="text-[13px] text-muted">{t('xpanelDatabases.common.version')}</div>
                  <div className="mt-1 font-mono text-[14px] text-text">
                    <Bdi>{workspace?.version ?? '—'}</Bdi>
                  </div>
                </div>
                <div>
                  <div className="text-[13px] text-muted">{t('xpanelDatabases.common.quota')}</div>
                  <div className="mt-1 text-[14px] font-medium text-text tabular-nums">{quotaDisplay}</div>
                </div>
                <div>
                  <div className="text-[13px] text-muted">{t('xpanelDatabases.common.observedAt')}</div>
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
      label: `${t('xpanelDatabases.tabs.pgUsers')} (${formatNumber(roleRows.length, locale)})`,
      content: (
        <DataTable
          rows={roleRows}
          columns={roleColumns}
          getRowId={row => row.key}
          getRowLabel={row => row.name}
          searchPlaceholder={t('xpanelDatabases.common.searchUsers')}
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
              {t('xpanelDatabases.pg.createRole')}
            </Button>
          }
          emptyTitle={t('xpanelDatabases.pg.noRolesTitle')}
          emptyDescription={t('xpanelDatabases.pg.noRolesDesc')}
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
              {t('xpanelDatabases.pg.createRole')}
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
        statusPill={
          <LiveReadState
            state={capabilityState}
            // The host-gated reason sits beside the status pill, not in a banner above the data.
            detail={!loading && workspace && !canManage ? serverStateLabel : undefined}
          />
        }
        primaryAction={{
          label: t('xpanelDatabases.pg.createDb'),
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
            label: t('xpanelDatabases.pg.createRole'),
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
            disabled: loading,
            onSelect: () => { void loadWorkspace() },
          },
        ]}
      />

      {loadError && (
        <ErrorState
          message={loadError.message}
          unknownOutcome={loadError.unknownOutcome}
          onRetry={loadWorkspace}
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
        title={t('xpanelDatabases.pg.createDb')}
        description={t('xpanelDatabases.pg.createDbDesc')}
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
        <Form id="pg-create-db-form" className="ds-form" onSubmit={(e) => { void handleCreateDatabase(e) }}>
          {dbError && <ErrorState message={dbError} />}
          <Field label={t('xpanelDatabases.mariadb.dbSuffixLabel')} required>
            {({ id, invalid }) => (
              <div className="flex items-center gap-2">
                <span className="rounded-control border border-line bg-subtle px-3 py-2 font-mono text-[14px] leading-[22px] text-text-2 shrink-0">
                  <Bdi>{`${resolvedUsername}_`}</Bdi>
                </span>
                <Input
                  id={id}
                  value={dbSuffix}
                  onChange={e => setDbSuffix(e.target.value)}
                  placeholder={t('xpanelDatabases.mariadb.dbSuffixPlaceholder')}
                  aria-invalid={invalid || undefined}
                  technicalLtr
                  maxLength={63}
                  autoFocus
                  required
                />
              </div>
            )}
          </Field>

          <Field label={t('xpanelDatabases.pg.ownerLabel')} required>
            {({ id }) => (
              <Select
                id={id}
                value={dbOwner}
                onValueChange={setDbOwner}
                options={savedUsers.map(u => ({ value: u.name, label: u.name }))}
                placeholder={t('xpanelDatabases.mariadb.selectUserPrompt')}
              />
            )}
          </Field>
        </Form>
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
        title={t('xpanelDatabases.pg.createRole')}
        description={t('xpanelDatabases.pg.createRoleDesc')}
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
        <Form id="pg-create-role-form" className="ds-form" onSubmit={(e) => { void handleCreateRole(e) }}>
          {roleError && <ErrorState message={roleError} />}
          <Field
            label={t('xpanelDatabases.pg.roleSuffixLabel')}
            required
            hint={t('xpanelDatabases.pg.roleHint', { name: `${resolvedUsername}_${roleSuffix.trim().toLowerCase()}` })}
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
                  placeholder={t('xpanelDatabases.mariadb.userNamePlaceholder')}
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

          <Field label={t('xpanelDatabases.common.password')} required hint={t('xpanelDatabases.mariadb.passwordHint')}>
            {({ id, describedBy, invalid }) => (
              <Input
                id={id}
                type="password"
                autoComplete="new-password"
                value={rolePassword}
                onChange={e => setRolePassword(e.target.value)}
                aria-describedby={describedBy}
                aria-invalid={invalid || undefined}
                technicalLtr
                minLength={8}
                maxLength={256}
                required
                onGenerate={setRolePassword}
              />
            )}
          </Field>
        </Form>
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
        title={t('xpanelDatabases.pg.resetPasswordTitle')}
        description={passwordTarget ? t('xpanelDatabases.pg.resetPasswordDesc', { name: passwordTarget.name }) : undefined}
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
        <Form id="pg-password-form" className="ds-form" onSubmit={(e) => { void handlePasswordSubmit(e) }}>
          {passwordError && <ErrorState message={passwordError} />}
          <Field label={t('xpanelDatabases.common.newPassword')} required hint={t('xpanelDatabases.mariadb.passwordHint')}>
            {({ id, describedBy, invalid }) => (
              <Input
                id={id}
                type="password"
                autoComplete="new-password"
                value={nextPassword}
                onChange={e => setNextPassword(e.target.value)}
                aria-describedby={describedBy}
                aria-invalid={invalid || undefined}
                technicalLtr
                minLength={8}
                maxLength={256}
                autoFocus
                required
                onGenerate={setNextPassword}
              />
            )}
          </Field>
        </Form>
      </Dialog>

      {/* Trash Confirm */}
      <ConfirmDialog
        reversible
        open={trashTarget !== null}
        onOpenChange={(open) => { if (!open) setTrashTarget(null) }}
        title={t('xpanelDatabases.pg.trashTitle')}
        description={trashTarget ? t('xpanelDatabases.pg.trashDesc', { name: trashTarget.name }) : ''}
        targetLabel={trashTarget?.name ?? ''}
        confirmLabel={t('xpanelDatabases.mariadb.moveToTrash')}
        destructive
        onConfirm={async () => {
          if (!trashTarget) return
          await trashPostgresDatabase(trashTarget.id, trashTarget.trashedAt)
          pushToast({ title: t('xpanelDatabases.pg.trashed', { name: trashTarget.name }), tone: 'ok' })
          await loadWorkspace()
        }}
      />

      {/* Purge Confirm */}
      <ConfirmDialog
        reversible={false}
        open={purgeTarget !== null}
        onOpenChange={(open) => { if (!open) setPurgeTarget(null) }}
        title={t('xpanelDatabases.pg.purgeTitle')}
        description={purgeTarget ? t('xpanelDatabases.pg.purgeDesc', { name: purgeTarget.name }) : ''}
        targetLabel={purgeTarget?.name ?? ''}
        confirmLabel={t('xpanelDatabases.mariadb.purge')}
        destructive
        onConfirm={async () => {
          if (!purgeTarget) return
          await purgePostgresDatabase(purgeTarget.id)
          pushToast({ title: t('xpanelDatabases.pg.purged', { name: purgeTarget.name }), tone: 'ok' })
          await loadWorkspace()
        }}
      />

      {/* Delete Role Confirm */}
      <ConfirmDialog
        reversible={false}
        open={deleteRoleTarget !== null}
        onOpenChange={(open) => { if (!open) setDeleteRoleTarget(null) }}
        title={t('xpanelDatabases.pg.deleteRoleTitle')}
        description={deleteRoleTarget ? t('xpanelDatabases.pg.deleteRoleDesc', { name: deleteRoleTarget.name }) : ''}
        targetLabel={deleteRoleTarget?.name ?? ''}
        confirmLabel={t('common.delete')}
        destructive
        onConfirm={async () => {
          if (!deleteRoleTarget) return
          await deletePostgresUser(deleteRoleTarget.id)
          pushToast({ title: t('xpanelDatabases.pg.roleDeleted', { name: deleteRoleTarget.name }), tone: 'ok' })
          await loadWorkspace()
        }}
      />
    </div>
  )
}

export default PostgreSqlPage
