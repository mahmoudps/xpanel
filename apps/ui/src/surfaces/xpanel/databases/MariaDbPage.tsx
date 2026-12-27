import {
  Camera,
  Check,
  Copy,
  Database,
  Download,
  KeyRound,
  Minus,
  Pencil,
  Plus,
  RefreshCw,
  RotateCcw,
  Shield,
  Trash2,
  Upload,
  Wrench,
} from 'lucide-react'
import { useCallback, useMemo, useState, type FormEvent } from 'react'
import { ActionMenu, type ActionMenuItem } from '../../../components/ActionMenu.tsx'
import { Bdi, DateCell } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Form } from '../../../components/Form.tsx'
import { Card } from '../../../components/Card.tsx'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { DataTable, type DataTableColumn, type RowAction } from '../../../components/DataTable.tsx'
import { Dialog } from '../../../components/Dialog.tsx'
import { Drawer } from '../../../components/Drawer.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Field } from '../../../components/Field.tsx'
import { Input } from '../../../components/Input.tsx'
import { LiveReadState } from '../../../components/LiveReadState.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { JobProgress, RunningJobs } from '../../../components/ProgressMeter.tsx'
import { Select } from '../../../components/Select.tsx'
import { TableSkeleton } from '../../../components/Skeleton.tsx'
import { StatusBadge, type StatusTone } from '../../../components/StatusBadge.tsx'
import { Switch } from '../../../components/Switch.tsx'
import { Tabs, type TabItem } from '../../../components/Tabs.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { ApiError } from '../../../lib/api-client.ts'
import { useAuth } from '../../../lib/auth-context.tsx'
import { formatDateTime, formatNumber } from '../../../lib/formatters.ts'
import { useJobRun } from '../../../lib/jobs.ts'
import { useLiveResource } from '../../../lib/live-resource.ts'
import type { CapabilityState } from '../../../lib/types.ts'
import {
  ADVANCED_MARIADB_PRIVILEGES,
  BASIC_MARIADB_PRIVILEGES,
  MATRIX_OVERVIEW_PRIVILEGES,
  countGrantUnits,
  createMariaDbDatabase,
  createMariaDbUser,
  deleteMariaDbUser,
  fetchMariaDbWorkspace,
  importMariaDbDump,
  purgeMariaDbDatabase,
  renameMariaDbDatabase,
  resetMariaDbUserPassword,
  restoreMariaDbDatabase,
  runMariaDbMaintenance,
  saveMariaDbUserGrant,
  trashMariaDbDatabase,
  validateOwnedSuffix,
} from './api.ts'
import { DatabaseSnapshots } from './DatabaseSnapshots.tsx'
import type {
  MariaDbMaintenanceReport,
  MariaDbRecord,
  MariaDbUserRecord,
  WorkspacePageProps,
} from './types.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import './messages.ts'

interface MatrixRow {
  readonly id: string
  readonly user: MariaDbUserRecord
  readonly database: MariaDbRecord
  readonly privileges: readonly string[]
}

export function MariaDbPage({ surface, section, page }: WorkspacePageProps) {
  const { locale, t, tPage, tSection } = useI18n()
  const { principal } = useAuth()
  const { pushToast } = useToast()

  const username = principal?.username ?? ''
  const defaultAccountId = principal?.accountId ?? ''
  const pageTitle = tPage(surface, page.id, page.name)
  const sectionTitle = tSection(surface, section.id, section.name)

  const [activeTab, setActiveTab] = useState<'databases' | 'users' | 'privileges'>('databases')
  const {
    data: workspace,
    loading,
    error: workspaceError,
    reload: loadWorkspace,
  } = useLiveResource(() => fetchMariaDbWorkspace(defaultAccountId), { deps: [defaultAccountId] })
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
  const accountId = workspace?.accountId ?? defaultAccountId
  const databases = useMemo<readonly MariaDbRecord[]>(() => workspace?.databases ?? [], [workspace])
  const users = useMemo<readonly MariaDbUserRecord[]>(() => workspace?.users ?? [], [workspace])
  const capabilityState: CapabilityState =
    workspaceError instanceof ApiError && workspaceError.status === 503 ? 'unavailable' : (page.disposition ?? 'verified')

  // Create database dialog
  const [createDbOpen, setCreateDbOpen] = useState(false)
  const [dbSuffix, setDbSuffix] = useState('')
  const [dbCreateError, setDbCreateError] = useState<string | null>(null)
  const [dbCreating, setDbCreating] = useState(false)

  // Create user dialog
  const [createUserOpen, setCreateUserOpen] = useState(false)
  const [userSuffix, setUserSuffix] = useState('')
  const [userPassword, setUserPassword] = useState('')
  const [initialDbId, setInitialDbId] = useState('')
  const [initialPrivs, setInitialPrivs] = useState<readonly string[]>(['SELECT', 'INSERT', 'UPDATE', 'DELETE'])
  const [userCreateError, setUserCreateError] = useState<string | null>(null)
  const [userCreating, setUserCreating] = useState(false)

  // Rename dialog
  const [renameTarget, setRenameTarget] = useState<MariaDbRecord | null>(null)
  const [renameSuffix, setRenameSuffix] = useState('')
  const [renameError, setRenameError] = useState<string | null>(null)
  const [renaming, setRenaming] = useState(false)

  // Import dialog
  const [importTarget, setImportTarget] = useState<MariaDbRecord | null>(null)
  const [importPath, setImportPath] = useState('')
  const [importSnapshot, setImportSnapshot] = useState(true)
  const [importError, setImportError] = useState<string | null>(null)
  const [importing, setImporting] = useState(false)
  const importJob = useJobRun()

  const [snapshotsOf, setSnapshotsOf] = useState<MariaDbRecord | null>(null)

  // Password reset dialog
  const [passwordTarget, setPasswordTarget] = useState<MariaDbUserRecord | null>(null)
  const [nextPassword, setNextPassword] = useState('')
  const [passwordError, setPasswordError] = useState<string | null>(null)
  const [passwordSaving, setPasswordSaving] = useState(false)

  // Maintenance report dialog
  const [maintenanceBusy, setMaintenanceBusy] = useState<string | null>(null)
  const [maintenanceReport, setMaintenanceReport] = useState<MariaDbMaintenanceReport | null>(null)
  const [maintenanceError, setMaintenanceError] = useState<string | null>(null)

  // Confirm dialogs
  const [trashTarget, setTrashTarget] = useState<MariaDbRecord | null>(null)
  const [restoringId, setRestoringId] = useState<string | null>(null)
  const [purgeTarget, setPurgeTarget] = useState<MariaDbRecord | null>(null)
  const [deleteUserTarget, setDeleteUserTarget] = useState<MariaDbUserRecord | null>(null)

  // Privilege matrix filter & drawer
  const [matrixDbFilter, setMatrixDbFilter] = useState<string>('all')
  const [grantDrawer, setGrantDrawer] = useState<{
    readonly user: MariaDbUserRecord
    readonly database: MariaDbRecord
    readonly expectedPrivileges: readonly string[] | null
  } | null>(null)
  const [grantSelection, setGrantSelection] = useState<readonly string[]>([])
  const [grantError, setGrantError] = useState<string | null>(null)
  const [grantSaving, setGrantSaving] = useState(false)
  const [showAdvancedPrivs, setShowAdvancedPrivs] = useState(false)

  const activeDatabases = useMemo(() => databases.filter(d => d.trashedAt === null), [databases])
  const trashedDatabases = useMemo(() => databases.filter(d => d.trashedAt !== null), [databases])

  const dbById = useMemo(() => {
    const map = new Map<string, MariaDbRecord>()
    for (const db of databases) map.set(db.id, db)
    return map
  }, [databases])

  const fullDbCandidate = useMemo(
    () => `${username}_${dbSuffix.trim()}`,
    [username, dbSuffix],
  )

  const fullUserCandidate = useMemo(() => {
    const clean = userSuffix.trim()
    return clean.startsWith(`${username}_`) ? clean : `${username}_${clean}`
  }, [username, userSuffix])

  const openGrantEditor = useCallback((user: MariaDbUserRecord, database: MariaDbRecord) => {
    const existing = user.grants.find(g => g.databaseId === database.id)?.privileges ?? null
    setGrantDrawer({ user, database, expectedPrivileges: existing })
    setGrantSelection(existing ? [...existing] : ['SELECT', 'INSERT', 'UPDATE', 'DELETE'])
    setGrantError(null)
    setShowAdvancedPrivs(
      Boolean(existing?.some(p => ADVANCED_MARIADB_PRIVILEGES.includes(p as typeof ADVANCED_MARIADB_PRIVILEGES[number]))),
    )
  }, [])

  const handleMaintenance = useCallback(async (db: MariaDbRecord, op: 'check' | 'repair') => {
    if (!accountId) return
    setMaintenanceBusy(`${db.id}:${op}`)
    setMaintenanceError(null)
    setMaintenanceReport(null)
    try {
      const report = await runMariaDbMaintenance(accountId, db.name, op)
      setMaintenanceReport(report)
    } catch (err) {
      const msg = err instanceof ApiError ? err.message : t('states.errorDefaultBody')
      setMaintenanceError(msg)
      pushToast({ title: t('xpanelDatabases.mariadb.maintenanceTitle', { name: db.name }), description: msg, tone: 'bad' })
    } finally {
      setMaintenanceBusy(null)
    }
  }, [accountId, pushToast, t])

  const handleRestore = useCallback(async (db: MariaDbRecord) => {
    if (!db.trashedAt) return
    setRestoringId(db.id)
    try {
      await restoreMariaDbDatabase(db.id, db.trashedAt)
      pushToast({ title: t('xpanelDatabases.mariadb.restored', { name: db.name }), tone: 'ok' })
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

  const handleCopySnippet = useCallback(async () => {
    const sampleDb = activeDatabases[0]?.name ?? `${username}_app`
    const sampleUser = users[0]?.name ?? `${username}_user`
    const snippet = `$pdo = new PDO('mysql:host=localhost;port=3306;dbname=${sampleDb};charset=utf8mb4', '${sampleUser}', $password);`
    try {
      await navigator.clipboard.writeText(snippet)
      pushToast({ title: t('xpanelDatabases.common.copied'), tone: 'ok' })
    } catch {
      pushToast({ title: t('xpanelDatabases.common.copyFailed'), tone: 'warn' })
    }
  }, [activeDatabases, users, username, pushToast, t])

  const handleCreateDatabase = async (e: FormEvent) => {
    e.preventDefault()
    if (dbCreating) return
    const suffixErr = validateOwnedSuffix(username, dbSuffix, 'mariadb', false)
    if (suffixErr) {
      setDbCreateError(t('xpanelDatabases.mariadb.invalidName'))
      return
    }
    setDbCreating(true)
    setDbCreateError(null)
    try {
      await createMariaDbDatabase(fullDbCandidate)
      pushToast({ title: t('xpanelDatabases.mariadb.dbCreated', { name: fullDbCandidate }), tone: 'ok' })
      setCreateDbOpen(false)
      setDbSuffix('')
      await loadWorkspace()
    } catch (err) {
      setDbCreateError(err instanceof ApiError ? err.message : t('states.errorDefaultBody'))
    } finally {
      setDbCreating(false)
    }
  }

  const handleCreateUser = async (e: FormEvent) => {
    e.preventDefault()
    if (userCreating) return
    const clean = userSuffix.trim()
    const suffixOnly = clean.startsWith(`${username}_`) ? clean.slice(username.length + 1) : clean
    if (validateOwnedSuffix(username, suffixOnly, 'mariadb', true)) {
      setUserCreateError(t('xpanelDatabases.mariadb.invalidName'))
      return
    }
    if (userPassword.length < 8 || userPassword.length > 256) {
      setUserCreateError(t('auth.passwordMinLength'))
      return
    }
    if (initialDbId && initialPrivs.length === 0) {
      setUserCreateError(t('xpanelDatabases.mariadb.selectAtLeastOnePriv'))
      return
    }
    setUserCreating(true)
    setUserCreateError(null)
    const secret = userPassword
    try {
      await createMariaDbUser({
        name: fullUserCandidate,
        password: secret,
        ...(initialDbId ? { databaseId: initialDbId, privileges: initialPrivs } : {}),
      })
      setUserPassword('')
      pushToast({ title: t('xpanelDatabases.mariadb.userCreated', { name: fullUserCandidate }), tone: 'ok' })
      setCreateUserOpen(false)
      setUserSuffix('')
      setInitialDbId('')
      await loadWorkspace()
    } catch (err) {
      setUserCreateError(err instanceof ApiError ? err.message : t('states.errorDefaultBody'))
    } finally {
      setUserCreating(false)
    }
  }

  const handleRenameSubmit = async (e: FormEvent) => {
    e.preventDefault()
    if (!renameTarget || renaming) return
    if (validateOwnedSuffix(username, renameSuffix, 'mariadb', false)) {
      setRenameError(t('xpanelDatabases.mariadb.invalidName'))
      return
    }
    const nextName = `${username}_${renameSuffix.trim()}`
    setRenaming(true)
    setRenameError(null)
    try {
      await renameMariaDbDatabase(renameTarget.id, nextName)
      pushToast({ title: t('xpanelDatabases.mariadb.renamed', { name: nextName }), tone: 'ok' })
      setRenameTarget(null)
      setRenameSuffix('')
      await loadWorkspace()
    } catch (err) {
      setRenameError(err instanceof ApiError ? err.message : t('states.errorDefaultBody'))
    } finally {
      setRenaming(false)
    }
  }

  const handleImportSubmit = async (e: FormEvent) => {
    e.preventDefault()
    if (!importTarget || importing) return
    const cleanPath = importPath.trim()
    if (!cleanPath) {
      setImportError(t('common.required'))
      return
    }
    const { id, name } = importTarget
    setImporting(true)
    setImportError(null)
    const started = importMariaDbDump(id, cleanPath, importSnapshot)
    try {
      await started
      setImportTarget(null)
    } catch (err) {
      setImportError(err instanceof ApiError ? err.message : t('states.errorDefaultBody'))
      return
    } finally {
      setImporting(false)
    }
    // The import goes on as a job, which the page shows.
    try {
      await importJob.follow(started)
      pushToast({ title: t('xpanelDatabases.mariadb.imported', { name }), tone: 'ok' })
    } catch (err) {
      pushToast({ title: err instanceof ApiError ? err.message : t('states.errorDefaultBody'), tone: 'bad' })
    }
    await loadWorkspace()
  }

  const handlePasswordSubmit = async (e: FormEvent) => {
    e.preventDefault()
    if (!passwordTarget || passwordSaving) return
    if (nextPassword.length < 8 || nextPassword.length > 256) {
      setPasswordError(t('auth.passwordMinLength'))
      return
    }
    setPasswordSaving(true)
    setPasswordError(null)
    const secret = nextPassword
    try {
      await resetMariaDbUserPassword(passwordTarget.id, secret)
      setNextPassword('')
      pushToast({ title: t('xpanelDatabases.mariadb.passwordResetDone', { name: passwordTarget.name }), tone: 'ok' })
      setPasswordTarget(null)
    } catch (err) {
      setPasswordError(err instanceof ApiError ? err.message : t('states.errorDefaultBody'))
    } finally {
      setPasswordSaving(false)
    }
  }

  const handleGrantSave = async () => {
    if (!grantDrawer || grantSaving) return
    if (grantSelection.length === 0) {
      setGrantError(t('xpanelDatabases.mariadb.selectAtLeastOnePriv'))
      return
    }
    setGrantSaving(true)
    setGrantError(null)
    try {
      await saveMariaDbUserGrant(
        grantDrawer.user.id,
        grantDrawer.database.id,
        grantSelection,
        grantDrawer.expectedPrivileges,
      )
      pushToast({
        title: t('xpanelDatabases.mariadb.privilegesSaved', {
          user: grantDrawer.user.name,
          database: grantDrawer.database.name,
        }),
        tone: 'ok',
      })
      setGrantDrawer(null)
      await loadWorkspace()
    } catch (err) {
      setGrantError(err instanceof ApiError ? err.message : t('states.errorDefaultBody'))
    } finally {
      setGrantSaving(false)
    }
  }

  const togglePrivilege = (list: readonly string[], setList: (next: readonly string[]) => void, priv: string) => {
    if (priv === 'ALL PRIVILEGES') {
      setList(list.includes('ALL PRIVILEGES') ? [] : ['ALL PRIVILEGES'])
      return
    }
    const withoutAll = list.filter(item => item !== 'ALL PRIVILEGES')
    setList(withoutAll.includes(priv) ? withoutAll.filter(item => item !== priv) : [...withoutAll, priv])
  }

  const dbColumns = useMemo<DataTableColumn<MariaDbRecord>[]>(() => [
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
      id: 'users',
      header: t('xpanelDatabases.common.users'),
      mobileRole: 'secondary',
      cell: (row) => {
        const assigned = users.filter(u => u.grants.some(g => g.databaseId === row.id))
        if (assigned.length === 0) {
          return <span className="text-muted text-[13px]">{t('xpanelDatabases.mariadb.noGrants')}</span>
        }
        return (
          <div className="flex flex-wrap gap-1.5">
            {assigned.map(u => (
              <span
                key={u.id}
                className="inline-flex items-center rounded-pill border border-line bg-subtle px-2 py-0.5 font-mono text-[12px] leading-[18px] text-text-2"
              >
                <Bdi>{u.name}</Bdi>
              </span>
            ))}
          </div>
        )
      },
    },
    {
      id: 'status',
      header: t('xpanelDatabases.common.status'),
      mobileRole: 'metric',
      cell: () => <StatusBadge tone="ok" label={t('xpanelDatabases.common.active')} />,
    },
  ], [t, users])

  const dbActions = useMemo<readonly RowAction<MariaDbRecord>[]>(() => [
    {
      id: 'check',
      action: (row) => {
        const running = maintenanceBusy === `${row.id}:check`
        return (
          <Button
            variant="secondary"
            size="sm"
            loading={running}
            disabled={running || maintenanceBusy === `${row.id}:repair`}
            onClick={() => { void handleMaintenance(row, 'check') }}
          >
            {t('xpanelDatabases.mariadb.checkDb')}
          </Button>
        )
      },
    },
    {
      id: 'menu',
      action: (row) => {
        const running = maintenanceBusy === `${row.id}:check` || maintenanceBusy === `${row.id}:repair`
        const items: ActionMenuItem[] = [
          {
            id: 'check',
            label: t('xpanelDatabases.mariadb.checkDb'),
            icon: <Shield className="size-4" />,
            disabled: running,
            onSelect: () => { void handleMaintenance(row, 'check') },
          },
          {
            id: 'repair',
            label: t('xpanelDatabases.mariadb.repairDb'),
            icon: <Wrench className="size-4" />,
            disabled: running,
            onSelect: () => { void handleMaintenance(row, 'repair') },
          },
          {
            id: 'rename',
            label: t('xpanelDatabases.mariadb.renameTitle'),
            icon: <Pencil className="size-4" />,
            onSelect: () => {
              const prefix = `${username}_`
              setRenameSuffix(row.name.startsWith(prefix) ? row.name.slice(prefix.length) : row.name)
              setRenameError(null)
              setRenameTarget(row)
            },
          },
          {
            id: 'export',
            label: t('xpanelDatabases.mariadb.exportSql'),
            icon: <Download className="size-4" />,
            onSelect: () => {
              window.location.assign(`/api/databases/${encodeURIComponent(row.id)}/dump`)
            },
          },
          {
            id: 'import',
            label: t('xpanelDatabases.mariadb.importTitle'),
            icon: <Upload className="size-4" />,
            onSelect: () => {
              setImportPath('')
              setImportSnapshot(true)
              setImportError(null)
              setImportTarget(row)
            },
          },
          {
            id: 'snapshots',
            label: t('xpanelDatabases.snapshots.title'),
            icon: <Camera className="size-4" />,
            onSelect: () => setSnapshotsOf(row),
          },
          {
            id: 'trash',
            label: t('xpanelDatabases.mariadb.moveToTrash'),
            icon: <Trash2 className="size-4" />,
            destructive: true,
            onSelect: () => setTrashTarget(row),
          },
        ]
        return <ActionMenu items={items} label={row.name} />
      },
    },
  ], [handleMaintenance, maintenanceBusy, t, username])

  const trashColumns = useMemo<DataTableColumn<MariaDbRecord>[]>(() => [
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
      id: 'trashedAt',
      header: t('xpanelDatabases.mariadb.trashedAt'),
      sortValue: row => row.trashedAt ?? '',
      mobileRole: 'secondary',
      cell: row => (
        <span className="text-[13px] text-text-2 tabular-nums">
          <DateCell>{formatDateTime(row.trashedAt, locale)}</DateCell>
        </span>
      ),
    },
    {
      id: 'status',
      header: t('xpanelDatabases.common.status'),
      mobileRole: 'metric',
      cell: () => <StatusBadge tone="warn" label={t('xpanelDatabases.common.trashed')} />,
    },
  ], [locale, t])

  const trashActions = useMemo<readonly RowAction<MariaDbRecord>[]>(() => [
    {
      id: 'restore',
      action: row => (
        <Button variant="secondary" size="sm" leadingIcon={<RotateCcw className="size-3.5" />} loading={restoringId === row.id} disabled={restoringId !== null} onClick={() => { void handleRestore(row) }}>
          {t('xpanelDatabases.mariadb.restore')}
        </Button>
      ),
    },
    {
      id: 'purge',
      action: row => (
        <Button variant="danger" size="sm" leadingIcon={<Trash2 className="size-3.5" />} onClick={() => setPurgeTarget(row)}>
          {t('xpanelDatabases.mariadb.purge')}
        </Button>
      ),
    },
  ], [handleRestore, restoringId, t])

  const userColumns = useMemo<DataTableColumn<MariaDbUserRecord>[]>(() => [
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
      id: 'grants',
      header: t('xpanelDatabases.tabs.privileges'),
      mobileRole: 'secondary',
      cell: (row) => {
        if (row.grants.length === 0) {
          return <span className="text-[13px] text-muted">{t('xpanelDatabases.mariadb.noGrants')}</span>
        }
        return (
          <div className="space-y-1">
            {row.grants.map((grant) => {
              const db = dbById.get(grant.databaseId)
              return (
                <div key={grant.databaseId} className="flex flex-wrap items-center gap-1.5 text-[13px]">
                  <span className="font-mono font-medium text-text">
                    <Bdi>{db?.name ?? grant.databaseId}</Bdi>
                  </span>
                  <span className="text-muted">:</span>
                  <span className="font-mono text-[12px] text-text-2">
                    <Bdi>{grant.privileges.join(', ')}</Bdi>
                  </span>
                </div>
              )
            })}
          </div>
        )
      },
    },
    {
      id: 'count',
      header: t('xpanelDatabases.common.databases'),
      numeric: true,
      sortValue: row => row.grants.length,
      mobileRole: 'metric',
      cell: row => <span className="tabular-nums">{formatNumber(row.grants.length, locale)}</span>,
    },
  ], [dbById, locale, t])

  const userActions = useMemo<readonly RowAction<MariaDbUserRecord>[]>(() => [
    {
      id: 'privileges',
      action: row => (
        <Button
          variant="secondary"
          size="sm"
          onClick={() => {
            if (activeDatabases[0]) {
              openGrantEditor(row, activeDatabases[0])
            } else {
              setActiveTab('privileges')
            }
          }}
          disabled={activeDatabases.length === 0}
        >
          {t('xpanelDatabases.mariadb.editPrivileges')}
        </Button>
      ),
    },
    {
      id: 'menu',
      action: row => (
        <ActionMenu
          label={row.name}
          items={[
            {
              id: 'password',
              label: t('xpanelDatabases.mariadb.resetPassword'),
              icon: <KeyRound className="size-4" />,
              onSelect: () => {
                setNextPassword('')
                setPasswordError(null)
                setPasswordTarget(row)
              },
            },
            {
              id: 'delete',
              label: t('xpanelDatabases.mariadb.deleteUser'),
              icon: <Trash2 className="size-4" />,
              destructive: true,
              onSelect: () => setDeleteUserTarget(row),
            },
          ]}
        />
      ),
    },
  ], [activeDatabases, openGrantEditor, t])

  const matrixRows = useMemo<MatrixRow[]>(() => {
    const targetDbs = matrixDbFilter === 'all'
      ? activeDatabases
      : activeDatabases.filter(d => d.id === matrixDbFilter)
    const rows: MatrixRow[] = []
    for (const db of targetDbs) {
      for (const user of users) {
        const grant = user.grants.find(g => g.databaseId === db.id)
        rows.push({
          id: `${user.id}:${db.id}`,
          user,
          database: db,
          privileges: grant?.privileges ?? [],
        })
      }
    }
    return rows
  }, [activeDatabases, matrixDbFilter, users])

  const matrixColumns = useMemo<DataTableColumn<MatrixRow>[]>(() => [
    {
      id: 'user',
      header: t('xpanelDatabases.common.user'),
      sortValue: row => row.user.name,
      mobileRole: 'primary',
      cell: row => (
        <span className="font-mono font-medium text-text">
          <Bdi>{row.user.name}</Bdi>
        </span>
      ),
    },
    {
      id: 'database',
      header: t('xpanelDatabases.common.database'),
      sortValue: row => row.database.name,
      mobileRole: 'secondary',
      cell: row => (
        <span className="font-mono text-text-2">
          <Bdi>{row.database.name}</Bdi>
        </span>
      ),
    },
    ...MATRIX_OVERVIEW_PRIVILEGES.map((priv): DataTableColumn<MatrixRow> => ({
      id: `priv-${priv}`,
      header: priv,
      cell: (row) => {
        const hasAll = row.privileges.includes('ALL PRIVILEGES')
        const granted = hasAll || row.privileges.includes(priv)
        return granted ? (
          <span className="inline-flex items-center justify-center size-6 rounded-pill bg-ok-soft text-ok" title={priv}>
            <Check className="size-3.5" aria-hidden="true" />
            <span className="sr-only">{t('common.yes')}</span>
          </span>
        ) : (
          <span className="inline-flex items-center justify-center size-6 rounded-pill bg-subtle text-muted" title={priv}>
            <Minus className="size-3.5" aria-hidden="true" />
            <span className="sr-only">{t('common.no')}</span>
          </span>
        )
      },
    })),
    {
      id: 'summary',
      header: 'ALL',
      mobileRole: 'metric',
      cell: (row) => {
        if (row.privileges.includes('ALL PRIVILEGES')) {
          return <StatusBadge tone="ok" label="ALL" />
        }
        if (row.privileges.length === 0) {
          return <StatusBadge tone="neutral" label={formatNumber(0, locale)} />
        }
        return <StatusBadge tone="info" label={formatNumber(row.privileges.length, locale)} />
      },
    },
  ], [locale, t])

  const matrixActions = useMemo<readonly RowAction<MatrixRow>[]>(() => [
    {
      id: 'privileges',
      action: row => (
        <Button variant="secondary" size="sm" onClick={() => openGrantEditor(row.user, row.database)}>
          {t('xpanelDatabases.mariadb.editPrivileges')}
        </Button>
      ),
    },
  ], [openGrantEditor, t])

  const tabItems: TabItem[] = [
    {
      value: 'databases',
      label: `${t('xpanelDatabases.tabs.databases')} (${formatNumber(activeDatabases.length, locale)})`,
      content: (
        <div className="space-y-6">
          <DataTable
            rows={activeDatabases}
            columns={dbColumns}
            rowActions={dbActions}
            getRowId={row => row.id}
            getRowLabel={row => row.name}
            searchPlaceholder={t('xpanelDatabases.common.searchDatabases')}
            searchMatcher={(row, q) => row.name.toLowerCase().includes(q)}
            emptyTitle={t('xpanelDatabases.mariadb.noDatabasesTitle')}
            emptyDescription={t('xpanelDatabases.mariadb.noDatabasesDesc')}
            emptyAction={
              <Button variant="primary" size="sm" leadingIcon={<Plus className="size-4" />} onClick={() => setCreateDbOpen(true)}>
                {t('xpanelDatabases.mariadb.createDb')}
              </Button>
            }
          />

          {trashedDatabases.length > 0 && (
            <div className="space-y-3">
              <h2 className="text-[20px] leading-[26px] font-semibold text-text">
                {t('xpanelDatabases.mariadb.trashSection')}
              </h2>
              <DataTable
                rows={trashedDatabases}
                columns={trashColumns}
                rowActions={trashActions}
                getRowId={row => row.id}
                getRowLabel={row => row.name}
                searchable={false}
              />
            </div>
          )}

          <Card className="ds-card--row">
            <h2 className="text-[20px] leading-(--ds-lh-20) font-semibold text-text">{t('xpanelDatabases.mariadb.connectionCard')}</h2>
            <dl className="grid min-w-0 grow basis-80 grid-cols-2 gap-4">
              <div>
                <dt className="text-[13px] leading-[20px] text-muted">{t('xpanelDatabases.mariadb.connectionHost')}</dt>
                <dd className="mt-1 font-mono text-[14px] leading-[22px] text-text">
                  <Bdi>localhost:3306</Bdi>
                </dd>
              </div>
              <div>
                <dt className="text-[13px] leading-[20px] text-muted">{t('xpanelDatabases.mariadb.newNamePrefix')}</dt>
                <dd className="mt-1 font-mono text-[14px] leading-[22px] text-text">
                  <Bdi>{username ? `${username}_` : '—'}</Bdi>
                </dd>
              </div>
            </dl>
            <Button variant="secondary" size="sm" leadingIcon={<Copy className="size-3.5" />} onClick={() => { void handleCopySnippet() }}>
              {t('xpanelDatabases.mariadb.copySnippet')}
            </Button>
          </Card>
        </div>
      ),
    },
    {
      value: 'users',
      label: `${t('xpanelDatabases.tabs.users')} (${formatNumber(users.length, locale)})`,
      content: (
        <DataTable
          rows={users}
          columns={userColumns}
          rowActions={userActions}
          getRowId={row => row.id}
          getRowLabel={row => row.name}
          searchPlaceholder={t('xpanelDatabases.common.searchUsers')}
          searchMatcher={(row, q) => row.name.toLowerCase().includes(q)}
          toolbarExtra={
            <Button variant="primary" size="sm" leadingIcon={<Plus className="size-4" />} onClick={() => setCreateUserOpen(true)}>
              {t('xpanelDatabases.mariadb.createUser')}
            </Button>
          }
          emptyTitle={t('xpanelDatabases.mariadb.noUsersTitle')}
          emptyDescription={t('xpanelDatabases.mariadb.noUsersDesc')}
          emptyAction={
            <Button variant="primary" size="sm" leadingIcon={<Plus className="size-4" />} onClick={() => setCreateUserOpen(true)}>
              {t('xpanelDatabases.mariadb.createUser')}
            </Button>
          }
        />
      ),
    },
    {
      value: 'privileges',
      label: t('xpanelDatabases.tabs.privileges'),
      content: (
        <DataTable
          rows={matrixRows}
          columns={matrixColumns}
          rowActions={matrixActions}
          getRowId={row => row.id}
          getRowLabel={row => `${row.user.name} ${row.database.name}`}
          searchPlaceholder={t('xpanelDatabases.common.searchUsers')}
          searchMatcher={(row, q) =>
            row.user.name.toLowerCase().includes(q) || row.database.name.toLowerCase().includes(q)
          }
          toolbarExtra={
            <div className="min-w-[200px]">
              <Select
                value={matrixDbFilter}
                onValueChange={setMatrixDbFilter}
                ariaLabel={t('xpanelDatabases.mariadb.matrixFilterDb')}
                options={[
                  { value: 'all', label: t('xpanelDatabases.mariadb.allDatabases') },
                  ...activeDatabases.map(db => ({ value: db.id, label: db.name })),
                ]}
              />
            </div>
          }
          emptyTitle={t('xpanelDatabases.mariadb.noUsersTitle')}
          emptyDescription={t('xpanelDatabases.mariadb.noUsersDesc')}
        />
      ),
    },
  ]

  const resultBadgeTone = (res: MariaDbMaintenanceReport['tables'][number]['result']): StatusTone => {
    if (res === 'ok' || res === 'repaired') return 'ok'
    if (res === 'not-supported') return 'warn'
    return 'bad'
  }

  const resultLabel = (res: MariaDbMaintenanceReport['tables'][number]['result']): string => {
    if (res === 'ok') return t('xpanelDatabases.mariadb.maintenanceOk')
    if (res === 'repaired') return t('xpanelDatabases.mariadb.maintenanceRepaired')
    if (res === 'corrupt') return t('xpanelDatabases.mariadb.maintenanceCorrupt')
    if (res === 'not-supported') return t('xpanelDatabases.mariadb.maintenanceNotSupported')
    return t('xpanelDatabases.mariadb.maintenanceFailed')
  }

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={[{ label: sectionTitle }, { label: pageTitle }]}
        statusPill={<LiveReadState state={capabilityState} />}
        primaryAction={{
          label: t('xpanelDatabases.mariadb.createDb'),
          icon: <Database className="size-4" />,
          onClick: () => {
            setDbCreateError(null)
            setCreateDbOpen(true)
          },
        }}
        secondaryActions={[
          {
            id: 'create-user',
            label: t('xpanelDatabases.mariadb.createUser'),
            icon: <Plus className="size-4" />,
            onSelect: () => {
              setUserCreateError(null)
              setCreateUserOpen(true)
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
      {importJob.job && <JobProgress job={importJob.job} />}
      <RunningJobs kindPrefix="restore.database-import" except={importJob.job?.id} />

      {loading ? (
        <TableSkeleton rows={5} columns={4} />
      ) : (
        <Tabs items={tabItems} value={activeTab} onValueChange={v => setActiveTab(v as typeof activeTab)} />
      )}

      {/* Create Database Dialog */}
      <Dialog
        open={createDbOpen}
        onOpenChange={(open) => {
          if (!dbCreating) setCreateDbOpen(open)
        }}
        title={t('xpanelDatabases.mariadb.createDb')}
        description={t('xpanelDatabases.mariadb.createDbDesc')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setCreateDbOpen(false)} disabled={dbCreating}>
              {t('common.cancel')}
            </Button>
            <Button type="submit" form="mariadb-create-db-form" variant="primary" loading={dbCreating} disabled={dbCreating}>
              {t('common.create')}
            </Button>
          </>
        }
      >
        <Form id="mariadb-create-db-form" className="ds-form" onSubmit={(e) => { void handleCreateDatabase(e) }}>
          {dbCreateError && <ErrorState message={dbCreateError} />}
          <Field
            label={t('xpanelDatabases.mariadb.dbSuffixLabel')}
            required
            hint={t('xpanelDatabases.mariadb.dbFullNameHint', {
              name: fullDbCandidate,
              units: formatNumber(countGrantUnits(fullDbCandidate), locale),
            })}
          >
            {({ id, describedBy, invalid }) => (
              <div className="flex items-center gap-2">
                <span className="rounded-control border border-line bg-subtle px-3 py-2 font-mono text-[14px] leading-[22px] text-text-2 shrink-0">
                  <Bdi>{`${username}_`}</Bdi>
                </span>
                <Input
                  id={id}
                  value={dbSuffix}
                  onChange={e => setDbSuffix(e.target.value)}
                  placeholder={t('xpanelDatabases.mariadb.dbSuffixPlaceholder')}
                  aria-describedby={describedBy}
                  aria-invalid={invalid || undefined}
                  technicalLtr
                  maxLength={64}
                  autoFocus
                  required
                />
              </div>
            )}
          </Field>
        </Form>
      </Dialog>

      {/* Create User Dialog */}
      <Dialog
        open={createUserOpen}
        onOpenChange={(open) => {
          if (!userCreating) {
            setCreateUserOpen(open)
            if (!open) setUserPassword('')
          }
        }}
        title={t('xpanelDatabases.mariadb.createUser')}
        description={t('xpanelDatabases.mariadb.createUserDesc')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setCreateUserOpen(false)} disabled={userCreating}>
              {t('common.cancel')}
            </Button>
            <Button type="submit" form="mariadb-create-user-form" variant="primary" loading={userCreating} disabled={userCreating}>
              {t('common.create')}
            </Button>
          </>
        }
      >
        <Form id="mariadb-create-user-form" className="ds-form" onSubmit={(e) => { void handleCreateUser(e) }}>
          {userCreateError && <ErrorState message={userCreateError} />}
          <Field
            label={t('xpanelDatabases.mariadb.userNameLabel')}
            required
            hint={t('xpanelDatabases.mariadb.userFullNameHint', { name: fullUserCandidate })}
          >
            {({ id, describedBy, invalid }) => (
              <Input
                id={id}
                value={userSuffix}
                onChange={e => setUserSuffix(e.target.value)}
                placeholder={t('xpanelDatabases.mariadb.userNamePlaceholder')}
                aria-describedby={describedBy}
                aria-invalid={invalid || undefined}
                technicalLtr
                maxLength={32}
                autoFocus
                required
              />
            )}
          </Field>

          <Field label={t('xpanelDatabases.common.password')} required hint={t('xpanelDatabases.mariadb.passwordHint')}>
            {({ id, describedBy, invalid }) => (
              <Input
                id={id}
                type="password"
                autoComplete="new-password"
                value={userPassword}
                onChange={e => setUserPassword(e.target.value)}
                aria-describedby={describedBy}
                aria-invalid={invalid || undefined}
                technicalLtr
                minLength={8}
                maxLength={256}
                required
                onGenerate={setUserPassword}
              />
            )}
          </Field>

          <Field label={t('xpanelDatabases.mariadb.initialGrantDb')}>
            {({ id }) => (
              <Select
                id={id}
                value={initialDbId || '__none__'}
                onValueChange={val => setInitialDbId(val === '__none__' ? '' : val)}
                options={[
                  { value: '__none__', label: t('xpanelDatabases.mariadb.noInitialGrant') },
                  ...activeDatabases.map(db => ({ value: db.id, label: db.name })),
                ]}
              />
            )}
          </Field>

          {initialDbId && (
            <fieldset className="space-y-2 rounded-control border border-line p-3">
              <legend className="px-1 text-[13px] font-medium text-text-2">{t('xpanelDatabases.mariadb.initialPrivileges')}</legend>
              <div className="grid grid-cols-2 sm:grid-cols-3 gap-2">
                {(['ALL PRIVILEGES', 'SELECT', 'INSERT', 'UPDATE', 'DELETE'] as const).map((priv) => {
                  const allSelected = initialPrivs.includes('ALL PRIVILEGES')
                  const checked = initialPrivs.includes(priv)
                  const disabled = priv !== 'ALL PRIVILEGES' && allSelected
                  return (
                    <label key={priv} className="inline-flex items-center gap-2 text-[13px] cursor-pointer">
                      <input
                        type="checkbox"
                        className="size-4 accent-accent cursor-pointer"
                        checked={checked}
                        disabled={disabled}
                        onChange={() => togglePrivilege(initialPrivs, setInitialPrivs, priv)}
                      />
                      <span className="font-mono"><Bdi>{priv}</Bdi></span>
                    </label>
                  )
                })}
              </div>
            </fieldset>
          )}
        </Form>
      </Dialog>

      {/* Rename Database Dialog */}
      <Dialog
        open={renameTarget !== null}
        onOpenChange={(open) => {
          if (!renaming && !open) setRenameTarget(null)
        }}
        title={t('xpanelDatabases.mariadb.renameTitle')}
        description={renameTarget ? t('xpanelDatabases.mariadb.renameDesc', { name: renameTarget.name }) : undefined}
        footer={
          <>
            <Button variant="secondary" onClick={() => setRenameTarget(null)} disabled={renaming}>
              {t('common.cancel')}
            </Button>
            <Button type="submit" form="mariadb-rename-form" variant="primary" loading={renaming} disabled={renaming}>
              {t('common.save')}
            </Button>
          </>
        }
      >
        <Form id="mariadb-rename-form" className="ds-form" onSubmit={(e) => { void handleRenameSubmit(e) }}>
          {renameError && <ErrorState message={renameError} />}
          <Field label={t('xpanelDatabases.mariadb.renameLabel')} required>
            {({ id, invalid }) => (
              <div className="flex items-center gap-2">
                <span className="rounded-control border border-line bg-subtle px-3 py-2 font-mono text-[14px] leading-[22px] text-text-2 shrink-0">
                  <Bdi>{`${username}_`}</Bdi>
                </span>
                <Input
                  id={id}
                  value={renameSuffix}
                  onChange={e => setRenameSuffix(e.target.value)}
                  aria-invalid={invalid || undefined}
                  technicalLtr
                  maxLength={64}
                  autoFocus
                  required
                />
              </div>
            )}
          </Field>
        </Form>
      </Dialog>

      {/* Import SQL Dump Dialog */}
      <Dialog
        open={importTarget !== null}
        onOpenChange={(open) => {
          if (!importing && !open) setImportTarget(null)
        }}
        title={t('xpanelDatabases.mariadb.importTitle')}
        description={importTarget ? t('xpanelDatabases.mariadb.importDesc', { name: importTarget.name }) : undefined}
        footer={
          <>
            <Button variant="secondary" onClick={() => setImportTarget(null)} disabled={importing}>
              {t('common.cancel')}
            </Button>
            <Button type="submit" form="mariadb-import-form" variant="primary" loading={importing} disabled={importing}>
              {t('common.apply')}
            </Button>
          </>
        }
      >
        <Form id="mariadb-import-form" className="ds-form" onSubmit={(e) => { void handleImportSubmit(e) }}>
          {importError && <ErrorState message={importError} />}
          <Field label={t('xpanelDatabases.mariadb.importLabel')} required>
            {({ id, invalid }) => (
              <Input
                id={id}
                value={importPath}
                onChange={e => setImportPath(e.target.value)}
                placeholder={t('xpanelDatabases.mariadb.importPlaceholder')}
                aria-invalid={invalid || undefined}
                technicalLtr
                autoFocus
                required
              />
            )}
          </Field>
          <Switch
            checked={importSnapshot}
            onCheckedChange={setImportSnapshot}
            label={t('xpanelDatabases.mariadb.importSnapshot')}
            description={t('xpanelDatabases.mariadb.importSnapshotHint')}
          />
        </Form>
      </Dialog>

      <DatabaseSnapshots database={snapshotsOf} onClose={() => setSnapshotsOf(null)} />

      {/* Reset User Password Dialog */}
      <Dialog
        open={passwordTarget !== null}
        onOpenChange={(open) => {
          if (!passwordSaving && !open) {
            setPasswordTarget(null)
            setNextPassword('')
          }
        }}
        title={t('xpanelDatabases.mariadb.resetPasswordTitle')}
        description={passwordTarget ? t('xpanelDatabases.mariadb.resetPasswordDesc', { name: passwordTarget.name }) : undefined}
        footer={
          <>
            <Button variant="secondary" onClick={() => setPasswordTarget(null)} disabled={passwordSaving}>
              {t('common.cancel')}
            </Button>
            <Button type="submit" form="mariadb-password-form" variant="primary" loading={passwordSaving} disabled={passwordSaving}>
              {t('common.save')}
            </Button>
          </>
        }
      >
        <Form id="mariadb-password-form" className="ds-form" onSubmit={(e) => { void handlePasswordSubmit(e) }}>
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

      {/* Maintenance Check / Repair Report Dialog */}
      <Dialog
        open={maintenanceReport !== null || maintenanceError !== null}
        onOpenChange={(open) => {
          if (!open) {
            setMaintenanceReport(null)
            setMaintenanceError(null)
          }
        }}
        title={t('xpanelDatabases.mariadb.maintenanceTitle', { name: maintenanceReport?.database ?? '' })}
        description={
          maintenanceReport
            ? maintenanceReport.action === 'repair'
              ? t('xpanelDatabases.mariadb.maintenanceRepairDesc', { name: maintenanceReport.database })
              : t('xpanelDatabases.mariadb.maintenanceCheckDesc', { name: maintenanceReport.database })
            : undefined
        }
        footer={
          <Button
            variant="primary"
            onClick={() => {
              setMaintenanceReport(null)
              setMaintenanceError(null)
            }}
          >
            {t('common.close')}
          </Button>
        }
      >
        {maintenanceError && <ErrorState message={maintenanceError} />}
        {maintenanceReport && maintenanceReport.tables.length === 0 && (
          <p className="text-[14px] leading-[22px] text-text-2">{t('xpanelDatabases.mariadb.maintenanceNoTables')}</p>
        )}
        {maintenanceReport && maintenanceReport.tables.length > 0 && (
          <div className="max-h-80 overflow-y-auto rounded-card border border-line">
            <table className="ds-table">
              <thead>
                <tr>
                  <th scope="col">{t('xpanelDatabases.common.tables')}</th>
                  <th scope="col">{t('xpanelDatabases.common.engine')}</th>
                  <th scope="col">{t('xpanelDatabases.mariadb.maintenanceResult')}</th>
                  <th scope="col">{t('xpanelDatabases.mariadb.maintenanceMessage')}</th>
                </tr>
              </thead>
              <tbody>
                {maintenanceReport.tables.map(tbl => (
                  <tr key={tbl.name}>
                    <td className="font-mono"><Bdi>{tbl.name}</Bdi></td>
                    <td className="font-mono text-text-2"><Bdi>{tbl.engine ?? '—'}</Bdi></td>
                    <td><StatusBadge tone={resultBadgeTone(tbl.result)} label={resultLabel(tbl.result)} /></td>
                    <td className="text-[13px] text-text-2">{tbl.message ?? '—'}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
      </Dialog>

      {/* Privileges Drawer */}
      <Drawer
        open={grantDrawer !== null}
        onOpenChange={(open) => {
          if (!grantSaving && !open) setGrantDrawer(null)
        }}
        title={
          grantDrawer
            ? t('xpanelDatabases.mariadb.privilegesTitle', { user: grantDrawer.user.name, database: grantDrawer.database.name })
            : t('xpanelDatabases.tabs.privileges')
        }
        description={
          grantDrawer
            ? t('xpanelDatabases.mariadb.privilegesDesc', { user: grantDrawer.user.name, database: grantDrawer.database.name })
            : undefined
        }
        footer={
          <>
            <Button variant="secondary" onClick={() => setGrantDrawer(null)} disabled={grantSaving}>
              {t('common.cancel')}
            </Button>
            <Button
              variant="primary"
              loading={grantSaving}
              disabled={grantSaving || grantSelection.length === 0}
              onClick={() => { void handleGrantSave() }}
            >
              {t('common.save')}
            </Button>
          </>
        }
      >
        {grantDrawer && (
          <div className="space-y-4">
            {grantError && <ErrorState message={grantError} />}

            <Field label={t('xpanelDatabases.common.database')}>
              {({ id }) => (
                <Select
                  id={id}
                  value={grantDrawer.database.id}
                  onValueChange={(nextDbId) => {
                    const nextDb = activeDatabases.find(d => d.id === nextDbId)
                    if (nextDb) openGrantEditor(grantDrawer.user, nextDb)
                  }}
                  options={activeDatabases.map(db => ({ value: db.id, label: db.name }))}
                />
              )}
            </Field>

            <div className="rounded-control border border-line bg-subtle p-3">
              <label className="inline-flex items-center gap-2.5 text-[14px] font-semibold text-text cursor-pointer min-h-[44px] sm:min-h-0">
                <input
                  type="checkbox"
                  className="size-4 accent-accent cursor-pointer"
                  checked={grantSelection.includes('ALL PRIVILEGES')}
                  onChange={() => togglePrivilege(grantSelection, setGrantSelection, 'ALL PRIVILEGES')}
                />
                <span className="font-mono"><Bdi>ALL PRIVILEGES</Bdi></span>
              </label>
            </div>

            <fieldset className="space-y-2">
              <legend className="text-[13px] font-semibold text-text-2">{t('xpanelDatabases.mariadb.basicPrivileges')}</legend>
              <div className="grid grid-cols-1 sm:grid-cols-2 gap-2">
                {BASIC_MARIADB_PRIVILEGES.map((priv) => {
                  const allSelected = grantSelection.includes('ALL PRIVILEGES')
                  return (
                    <label key={priv} className="inline-flex items-center gap-2 text-[13px] cursor-pointer min-h-[36px]">
                      <input
                        type="checkbox"
                        className="size-4 accent-accent cursor-pointer"
                        checked={allSelected || grantSelection.includes(priv)}
                        disabled={allSelected}
                        onChange={() => togglePrivilege(grantSelection, setGrantSelection, priv)}
                      />
                      <span className="font-mono"><Bdi>{priv}</Bdi></span>
                    </label>
                  )
                })}
              </div>
            </fieldset>

            <div className="pt-2 border-t border-line">
              <Button
                variant="ghost"
                size="sm"
                onClick={() => setShowAdvancedPrivs(prev => !prev)}
              >
                {t('xpanelDatabases.mariadb.advancedPrivileges')} ({formatNumber(ADVANCED_MARIADB_PRIVILEGES.length, locale)})
              </Button>

              {showAdvancedPrivs && (
                <div className="mt-3 grid grid-cols-1 gap-2">
                  {ADVANCED_MARIADB_PRIVILEGES.map((priv) => {
                    const allSelected = grantSelection.includes('ALL PRIVILEGES')
                    return (
                      <label key={priv} className="inline-flex items-center gap-2 text-[13px] cursor-pointer min-h-[36px]">
                        <input
                          type="checkbox"
                          className="size-4 accent-accent cursor-pointer"
                          checked={allSelected || grantSelection.includes(priv)}
                          disabled={allSelected}
                          onChange={() => togglePrivilege(grantSelection, setGrantSelection, priv)}
                        />
                        <span className="font-mono"><Bdi>{priv}</Bdi></span>
                      </label>
                    )
                  })}
                </div>
              )}
            </div>
          </div>
        )}
      </Drawer>

      {/* Trash Confirm */}
      <ConfirmDialog
        reversible
        open={trashTarget !== null}
        onOpenChange={(open) => { if (!open) setTrashTarget(null) }}
        title={t('xpanelDatabases.mariadb.trashTitle')}
        description={trashTarget ? t('xpanelDatabases.mariadb.trashDesc', { name: trashTarget.name }) : ''}
        targetLabel={trashTarget?.name ?? ''}
        confirmLabel={t('xpanelDatabases.mariadb.moveToTrash')}
        destructive
        onConfirm={async () => {
          if (!trashTarget) return
          await trashMariaDbDatabase(trashTarget.id, trashTarget.trashedAt)
          pushToast({ title: t('xpanelDatabases.mariadb.trashed', { name: trashTarget.name }), tone: 'ok' })
          await loadWorkspace()
        }}
      />

      {/* Purge Confirm */}
      <ConfirmDialog
        reversible={false}
        open={purgeTarget !== null}
        onOpenChange={(open) => { if (!open) setPurgeTarget(null) }}
        title={t('xpanelDatabases.mariadb.purgeTitle')}
        description={purgeTarget ? t('xpanelDatabases.mariadb.purgeDesc', { name: purgeTarget.name }) : ''}
        targetLabel={purgeTarget?.name ?? ''}
        confirmLabel={t('xpanelDatabases.mariadb.purge')}
        destructive
        onConfirm={async () => {
          if (!purgeTarget) return
          await purgeMariaDbDatabase(purgeTarget.id)
          pushToast({ title: t('xpanelDatabases.mariadb.purged', { name: purgeTarget.name }), tone: 'ok' })
          await loadWorkspace()
        }}
      />

      {/* Delete User Confirm */}
      <ConfirmDialog
        reversible={false}
        open={deleteUserTarget !== null}
        onOpenChange={(open) => { if (!open) setDeleteUserTarget(null) }}
        title={t('xpanelDatabases.mariadb.deleteUserTitle')}
        description={deleteUserTarget ? t('xpanelDatabases.mariadb.deleteUserDesc', { name: deleteUserTarget.name }) : ''}
        targetLabel={deleteUserTarget?.name ?? ''}
        confirmLabel={t('xpanelDatabases.mariadb.deleteUser')}
        destructive
        onConfirm={async () => {
          if (!deleteUserTarget) return
          await deleteMariaDbUser(deleteUserTarget.id)
          pushToast({ title: t('xpanelDatabases.mariadb.userDeleted', { name: deleteUserTarget.name }), tone: 'ok' })
          await loadWorkspace()
        }}
      />
    </div>
  )
}

export default MariaDbPage
