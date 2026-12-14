import {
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
import { useCallback, useEffect, useMemo, useState, type FormEvent } from 'react'
import { ActionMenu, type ActionMenuItem } from '../../../components/ActionMenu.tsx'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Card, CardBody, CardHeader } from '../../../components/Card.tsx'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { DataTable, type DataTableColumn } from '../../../components/DataTable.tsx'
import { Dialog } from '../../../components/Dialog.tsx'
import { Drawer } from '../../../components/Drawer.tsx'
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
import { formatDateTime, formatNumber } from '../../../lib/formatters.ts'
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
  generateStrongPassword,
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
import { useDbI18n } from './i18n.ts'
import type {
  MariaDbMaintenanceReport,
  MariaDbRecord,
  MariaDbUserRecord,
  WorkspacePageProps,
} from './types.ts'

interface MatrixRow {
  readonly id: string
  readonly user: MariaDbUserRecord
  readonly database: MariaDbRecord
  readonly privileges: readonly string[]
}

export function MariaDbPage({ surface, section, page }: WorkspacePageProps) {
  const { locale, t, tPage, tSection, td } = useDbI18n()
  const { principal } = useAuth()
  const { pushToast } = useToast()

  const username = principal?.username ?? ''
  const defaultAccountId = principal?.accountId ?? ''
  const pageTitle = tPage(surface, page.id, page.name)
  const sectionTitle = tSection(surface, section.id, section.name)

  const [activeTab, setActiveTab] = useState<'databases' | 'users' | 'privileges'>('databases')
  const [loading, setLoading] = useState(true)
  const [refreshing, setRefreshing] = useState(false)
  const [loadError, setLoadError] = useState<{ message: string; unknownOutcome: boolean } | null>(null)
  const [accountId, setAccountId] = useState(defaultAccountId)
  const [databases, setDatabases] = useState<readonly MariaDbRecord[]>([])
  const [users, setUsers] = useState<readonly MariaDbUserRecord[]>([])
  const [capabilityState, setCapabilityState] = useState<CapabilityState>(page.disposition ?? 'verified')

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
  const [importError, setImportError] = useState<string | null>(null)
  const [importing, setImporting] = useState(false)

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
  const [restoreTarget, setRestoreTarget] = useState<MariaDbRecord | null>(null)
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

  const loadWorkspace = useCallback(async (isInitial = false) => {
    if (isInitial) setLoading(true)
    else setRefreshing(true)
    setLoadError(null)
    try {
      const result = await fetchMariaDbWorkspace(defaultAccountId)
      setAccountId(result.accountId)
      setDatabases(result.databases)
      setUsers(result.users)
      setCapabilityState(page.disposition ?? 'verified')
    } catch (err) {
      const msg = err instanceof ApiError ? err.message : t('states.errorDefaultBody')
      const unknownOutcome = err instanceof ApiError ? err.unknownOutcome : false
      setLoadError({ message: msg, unknownOutcome })
      if (err instanceof ApiError && err.status === 503) {
        setCapabilityState('unavailable')
      }
    } finally {
      setLoading(false)
      setRefreshing(false)
    }
  }, [defaultAccountId, page.disposition, t])

  useEffect(() => {
    void loadWorkspace(true)
  }, [loadWorkspace])

  const activeDatabases = useMemo(() => databases.filter(d => d.trashedAt === null), [databases])
  const trashedDatabases = useMemo(() => databases.filter(d => d.trashedAt !== null), [databases])

  const dbById = useMemo(() => {
    const map = new Map<string, MariaDbRecord>()
    for (const db of databases) map.set(db.id, db)
    return map
  }, [databases])

  const fullDbCandidate = useMemo(
    () => `${username}_${dbSuffix.trim().toLowerCase()}`,
    [username, dbSuffix],
  )

  const fullUserCandidate = useMemo(() => {
    const clean = userSuffix.trim().toLowerCase()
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
      pushToast({ title: td('mariadb.maintenanceTitle', { name: db.name }), description: msg, tone: 'bad' })
    } finally {
      setMaintenanceBusy(null)
    }
  }, [accountId, pushToast, t, td])

  const handleCopySnippet = useCallback(async () => {
    const sampleDb = activeDatabases[0]?.name ?? `${username}_app`
    const sampleUser = users[0]?.name ?? `${username}_user`
    const snippet = `$pdo = new PDO('mysql:host=localhost;port=3306;dbname=${sampleDb};charset=utf8mb4', '${sampleUser}', $password);`
    try {
      await navigator.clipboard.writeText(snippet)
      pushToast({ title: td('common.copied'), tone: 'ok' })
    } catch {
      pushToast({ title: td('common.copyFailed'), tone: 'warn' })
    }
  }, [activeDatabases, users, username, pushToast, td])

  const handleCreateDatabase = async (e: FormEvent) => {
    e.preventDefault()
    if (dbCreating) return
    const suffixErr = validateOwnedSuffix(username, dbSuffix, 'mariadb', false)
    if (suffixErr) {
      setDbCreateError(td('mariadb.invalidName'))
      return
    }
    setDbCreating(true)
    setDbCreateError(null)
    try {
      await createMariaDbDatabase(fullDbCandidate)
      pushToast({ title: td('mariadb.dbCreated', { name: fullDbCandidate }), tone: 'ok' })
      setCreateDbOpen(false)
      setDbSuffix('')
      await loadWorkspace(false)
    } catch (err) {
      setDbCreateError(err instanceof ApiError ? err.message : t('states.errorDefaultBody'))
    } finally {
      setDbCreating(false)
    }
  }

  const handleCreateUser = async (e: FormEvent) => {
    e.preventDefault()
    if (userCreating) return
    const clean = userSuffix.trim().toLowerCase()
    const suffixOnly = clean.startsWith(`${username}_`) ? clean.slice(username.length + 1) : clean
    if (validateOwnedSuffix(username, suffixOnly, 'mariadb', true)) {
      setUserCreateError(td('mariadb.invalidName'))
      return
    }
    if (userPassword.length < 8 || userPassword.length > 256) {
      setUserCreateError(t('auth.passwordMinLength'))
      return
    }
    if (initialDbId && initialPrivs.length === 0) {
      setUserCreateError(td('mariadb.selectAtLeastOnePriv'))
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
      pushToast({ title: td('mariadb.userCreated', { name: fullUserCandidate }), tone: 'ok' })
      setCreateUserOpen(false)
      setUserSuffix('')
      setInitialDbId('')
      await loadWorkspace(false)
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
      setRenameError(td('mariadb.invalidName'))
      return
    }
    const nextName = `${username}_${renameSuffix.trim().toLowerCase()}`
    setRenaming(true)
    setRenameError(null)
    try {
      await renameMariaDbDatabase(renameTarget.id, nextName)
      pushToast({ title: td('mariadb.renamed', { name: nextName }), tone: 'ok' })
      setRenameTarget(null)
      setRenameSuffix('')
      await loadWorkspace(false)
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
    setImporting(true)
    setImportError(null)
    try {
      await importMariaDbDump(importTarget.id, cleanPath)
      pushToast({ title: td('mariadb.imported', { name: importTarget.name }), tone: 'ok' })
      setImportTarget(null)
      setImportPath('')
      await loadWorkspace(false)
    } catch (err) {
      setImportError(err instanceof ApiError ? err.message : t('states.errorDefaultBody'))
    } finally {
      setImporting(false)
    }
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
      pushToast({ title: td('mariadb.passwordResetDone', { name: passwordTarget.name }), tone: 'ok' })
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
      setGrantError(td('mariadb.selectAtLeastOnePriv'))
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
        title: td('mariadb.privilegesSaved', {
          user: grantDrawer.user.name,
          database: grantDrawer.database.name,
        }),
        tone: 'ok',
      })
      setGrantDrawer(null)
      await loadWorkspace(false)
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
      id: 'users',
      header: td('common.users'),
      mobileRole: 'secondary',
      cell: (row) => {
        const assigned = users.filter(u => u.grants.some(g => g.databaseId === row.id))
        if (assigned.length === 0) {
          return <span className="text-muted text-[13px]">{td('mariadb.noGrants')}</span>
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
      header: td('common.status'),
      mobileRole: 'metric',
      cell: () => <StatusBadge tone="ok" label={td('common.active')} />,
    },
    {
      id: 'actions',
      header: td('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: (row) => {
        const checking = maintenanceBusy === `${row.id}:check`
        const repairing = maintenanceBusy === `${row.id}:repair`
        const menuItems: ActionMenuItem[] = [
          {
            id: 'check',
            label: td('mariadb.checkDb'),
            icon: <Shield className="size-4" />,
            disabled: checking || repairing,
            onSelect: () => { void handleMaintenance(row, 'check') },
          },
          {
            id: 'repair',
            label: td('mariadb.repairDb'),
            icon: <Wrench className="size-4" />,
            disabled: checking || repairing,
            onSelect: () => { void handleMaintenance(row, 'repair') },
          },
          {
            id: 'rename',
            label: td('mariadb.renameTitle'),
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
            label: td('mariadb.exportSql'),
            icon: <Download className="size-4" />,
            onSelect: () => {
              window.location.assign(`/api/databases/${encodeURIComponent(row.id)}/dump`)
            },
          },
          {
            id: 'import',
            label: td('mariadb.importTitle'),
            icon: <Upload className="size-4" />,
            onSelect: () => {
              setImportPath('')
              setImportError(null)
              setImportTarget(row)
            },
          },
          {
            id: 'trash',
            label: td('mariadb.moveToTrash'),
            icon: <Trash2 className="size-4" />,
            destructive: true,
            onSelect: () => setTrashTarget(row),
          },
        ]
        return (
          <div className="inline-flex items-center justify-end gap-2">
            <Button
              variant="secondary"
              size="sm"
              loading={checking}
              disabled={checking || repairing}
              onClick={() => { void handleMaintenance(row, 'check') }}
            >
              {td('mariadb.checkDb')}
            </Button>
            <ActionMenu items={menuItems} label={row.name} />
          </div>
        )
      },
    },
  ], [handleMaintenance, maintenanceBusy, td, username, users])

  const trashColumns = useMemo<DataTableColumn<MariaDbRecord>[]>(() => [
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
      id: 'trashedAt',
      header: td('mariadb.trashedAt'),
      sortValue: row => row.trashedAt ?? '',
      mobileRole: 'secondary',
      cell: row => (
        <span className="text-[13px] text-text-2 tabular-nums">
          <Bdi>{formatDateTime(row.trashedAt, locale)}</Bdi>
        </span>
      ),
    },
    {
      id: 'status',
      header: td('common.status'),
      mobileRole: 'metric',
      cell: () => <StatusBadge tone="warn" label={td('common.trashed')} />,
    },
    {
      id: 'actions',
      header: td('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: row => (
        <div className="inline-flex items-center justify-end gap-2">
          <Button variant="secondary" size="sm" leadingIcon={<RotateCcw className="size-3.5" />} onClick={() => setRestoreTarget(row)}>
            {td('mariadb.restore')}
          </Button>
          <Button variant="danger" size="sm" leadingIcon={<Trash2 className="size-3.5" />} onClick={() => setPurgeTarget(row)}>
            {td('mariadb.purge')}
          </Button>
        </div>
      ),
    },
  ], [locale, td])

  const userColumns = useMemo<DataTableColumn<MariaDbUserRecord>[]>(() => [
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
      id: 'grants',
      header: td('tabs.privileges'),
      mobileRole: 'secondary',
      cell: (row) => {
        if (row.grants.length === 0) {
          return <span className="text-[13px] text-muted">{td('mariadb.noGrants')}</span>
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
      header: td('common.databases'),
      numeric: true,
      sortValue: row => row.grants.length,
      mobileRole: 'metric',
      cell: row => <span className="tabular-nums">{formatNumber(row.grants.length, locale)}</span>,
    },
    {
      id: 'actions',
      header: td('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: row => (
        <div className="inline-flex items-center justify-end gap-2">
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
            {td('mariadb.editPrivileges')}
          </Button>
          <ActionMenu
            label={row.name}
            items={[
              {
                id: 'password',
                label: td('mariadb.resetPassword'),
                icon: <KeyRound className="size-4" />,
                onSelect: () => {
                  setNextPassword('')
                  setPasswordError(null)
                  setPasswordTarget(row)
                },
              },
              {
                id: 'delete',
                label: td('mariadb.deleteUser'),
                icon: <Trash2 className="size-4" />,
                destructive: true,
                onSelect: () => setDeleteUserTarget(row),
              },
            ]}
          />
        </div>
      ),
    },
  ], [activeDatabases, dbById, locale, openGrantEditor, td])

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
      header: td('common.user'),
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
      header: td('common.database'),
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
    {
      id: 'actions',
      header: td('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: row => (
        <Button variant="secondary" size="sm" onClick={() => openGrantEditor(row.user, row.database)}>
          {td('mariadb.editPrivileges')}
        </Button>
      ),
    },
  ], [locale, openGrantEditor, t, td])

  const tabItems: TabItem[] = [
    {
      value: 'databases',
      label: `${td('tabs.databases')} (${formatNumber(activeDatabases.length, locale)})`,
      content: (
        <div className="space-y-6">
          <DataTable
            rows={activeDatabases}
            columns={dbColumns}
            getRowId={row => row.id}
            getRowLabel={row => row.name}
            searchPlaceholder={td('common.searchDatabases')}
            searchMatcher={(row, q) => row.name.toLowerCase().includes(q)}
            emptyTitle={td('mariadb.noDatabasesTitle')}
            emptyDescription={td('mariadb.noDatabasesDesc')}
            emptyAction={
              <Button variant="primary" size="sm" leadingIcon={<Plus className="size-4" />} onClick={() => setCreateDbOpen(true)}>
                {td('mariadb.createDb')}
              </Button>
            }
          />

          {trashedDatabases.length > 0 && (
            <div className="space-y-3">
              <h2 className="m-0 text-[20px] leading-[26px] font-semibold text-text">
                {td('mariadb.trashSection')}
              </h2>
              <DataTable
                rows={trashedDatabases}
                columns={trashColumns}
                getRowId={row => row.id}
                getRowLabel={row => row.name}
                searchable={false}
              />
            </div>
          )}

          <Card>
            <CardHeader
              title={td('mariadb.connectionCard')}
              actions={
                <Button variant="secondary" size="sm" leadingIcon={<Copy className="size-3.5" />} onClick={() => { void handleCopySnippet() }}>
                  {td('mariadb.copySnippet')}
                </Button>
              }
            />
            <CardBody>
              <div className="grid grid-cols-1 md:grid-cols-2 gap-4">
                <div>
                  <div className="text-[13px] leading-[20px] text-muted">{td('mariadb.connectionHost')}</div>
                  <div className="mt-1 font-mono text-[14px] leading-[22px] text-text">
                    <Bdi>localhost:3306</Bdi>
                  </div>
                </div>
                <div>
                  <div className="text-[13px] leading-[20px] text-muted">{td('common.account')}</div>
                  <div className="mt-1 font-mono text-[14px] leading-[22px] text-text">
                    <Bdi>{username ? `${username}_*` : '—'}</Bdi>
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
      label: `${td('tabs.users')} (${formatNumber(users.length, locale)})`,
      content: (
        <DataTable
          rows={users}
          columns={userColumns}
          getRowId={row => row.id}
          getRowLabel={row => row.name}
          searchPlaceholder={td('common.searchUsers')}
          searchMatcher={(row, q) => row.name.toLowerCase().includes(q)}
          toolbarExtra={
            <Button variant="primary" size="sm" leadingIcon={<Plus className="size-4" />} onClick={() => setCreateUserOpen(true)}>
              {td('mariadb.createUser')}
            </Button>
          }
          emptyTitle={td('mariadb.noUsersTitle')}
          emptyDescription={td('mariadb.noUsersDesc')}
          emptyAction={
            <Button variant="primary" size="sm" leadingIcon={<Plus className="size-4" />} onClick={() => setCreateUserOpen(true)}>
              {td('mariadb.createUser')}
            </Button>
          }
        />
      ),
    },
    {
      value: 'privileges',
      label: td('tabs.privileges'),
      content: (
        <DataTable
          rows={matrixRows}
          columns={matrixColumns}
          getRowId={row => row.id}
          getRowLabel={row => `${row.user.name} ${row.database.name}`}
          searchPlaceholder={td('common.searchUsers')}
          searchMatcher={(row, q) =>
            row.user.name.toLowerCase().includes(q) || row.database.name.toLowerCase().includes(q)
          }
          toolbarExtra={
            <div className="min-w-[200px]">
              <Select
                value={matrixDbFilter}
                onValueChange={setMatrixDbFilter}
                ariaLabel={td('mariadb.matrixFilterDb')}
                options={[
                  { value: 'all', label: td('mariadb.allDatabases') },
                  ...activeDatabases.map(db => ({ value: db.id, label: db.name })),
                ]}
              />
            </div>
          }
          emptyTitle={td('mariadb.noUsersTitle')}
          emptyDescription={td('mariadb.noUsersDesc')}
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
    if (res === 'ok') return td('mariadb.maintenanceOk')
    if (res === 'repaired') return td('mariadb.maintenanceRepaired')
    if (res === 'corrupt') return td('mariadb.maintenanceCorrupt')
    if (res === 'not-supported') return td('mariadb.maintenanceNotSupported')
    return td('mariadb.maintenanceFailed')
  }

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={[{ label: sectionTitle }, { label: pageTitle }]}
        statusPill={<LiveReadState state={capabilityState} />}
        primaryAction={{
          label: td('mariadb.createDb'),
          icon: <Database className="size-4" />,
          onClick: () => {
            setDbCreateError(null)
            setCreateDbOpen(true)
          },
        }}
        secondaryActions={[
          {
            id: 'create-user',
            label: td('mariadb.createUser'),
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
        title={td('mariadb.createDb')}
        description={td('mariadb.createDbDesc')}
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
        <form id="mariadb-create-db-form" className="ds-form" onSubmit={(e) => { void handleCreateDatabase(e) }} noValidate>
          {dbCreateError && <ErrorState message={dbCreateError} />}
          <Field
            label={td('mariadb.dbSuffixLabel')}
            required
            hint={td('mariadb.dbFullNameHint', {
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
                  placeholder={td('mariadb.dbSuffixPlaceholder')}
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
        </form>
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
        title={td('mariadb.createUser')}
        description={td('mariadb.createUserDesc')}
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
        <form id="mariadb-create-user-form" className="ds-form" onSubmit={(e) => { void handleCreateUser(e) }} noValidate>
          {userCreateError && <ErrorState message={userCreateError} />}
          <Field
            label={td('mariadb.userNameLabel')}
            required
            hint={td('mariadb.userFullNameHint', { name: fullUserCandidate })}
          >
            {({ id, describedBy, invalid }) => (
              <Input
                id={id}
                value={userSuffix}
                onChange={e => setUserSuffix(e.target.value)}
                placeholder={td('mariadb.userNamePlaceholder')}
                aria-describedby={describedBy}
                aria-invalid={invalid || undefined}
                technicalLtr
                maxLength={32}
                autoFocus
                required
              />
            )}
          </Field>

          <Field label={td('common.password')} required hint={td('mariadb.passwordHint')}>
            {({ id, describedBy, invalid }) => (
              <div className="space-y-2">
                <Input
                  id={id}
                  type="password"
                  autoComplete="new-password"
                  value={userPassword}
                  onChange={e => setUserPassword(e.target.value)}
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
                  onClick={() => setUserPassword(generateStrongPassword())}
                >
                  {td('common.generate')}
                </Button>
              </div>
            )}
          </Field>

          <Field label={td('mariadb.initialGrantDb')}>
            {({ id }) => (
              <Select
                id={id}
                value={initialDbId || '__none__'}
                onValueChange={val => setInitialDbId(val === '__none__' ? '' : val)}
                options={[
                  { value: '__none__', label: td('mariadb.noInitialGrant') },
                  ...activeDatabases.map(db => ({ value: db.id, label: db.name })),
                ]}
              />
            )}
          </Field>

          {initialDbId && (
            <fieldset className="space-y-2 rounded-control border border-line p-3">
              <legend className="px-1 text-[13px] font-medium text-text-2">{td('mariadb.initialPrivileges')}</legend>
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
        </form>
      </Dialog>

      {/* Rename Database Dialog */}
      <Dialog
        open={renameTarget !== null}
        onOpenChange={(open) => {
          if (!renaming && !open) setRenameTarget(null)
        }}
        title={td('mariadb.renameTitle')}
        description={renameTarget ? td('mariadb.renameDesc', { name: renameTarget.name }) : undefined}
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
        <form id="mariadb-rename-form" className="ds-form" onSubmit={(e) => { void handleRenameSubmit(e) }} noValidate>
          {renameError && <ErrorState message={renameError} />}
          <Field label={td('mariadb.renameLabel')} required>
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
        </form>
      </Dialog>

      {/* Import SQL Dump Dialog */}
      <Dialog
        open={importTarget !== null}
        onOpenChange={(open) => {
          if (!importing && !open) setImportTarget(null)
        }}
        title={td('mariadb.importTitle')}
        description={importTarget ? td('mariadb.importDesc', { name: importTarget.name }) : undefined}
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
        <form id="mariadb-import-form" className="ds-form" onSubmit={(e) => { void handleImportSubmit(e) }} noValidate>
          {importError && <ErrorState message={importError} />}
          <Field label={td('mariadb.importLabel')} required>
            {({ id, invalid }) => (
              <Input
                id={id}
                value={importPath}
                onChange={e => setImportPath(e.target.value)}
                placeholder={td('mariadb.importPlaceholder')}
                aria-invalid={invalid || undefined}
                technicalLtr
                autoFocus
                required
              />
            )}
          </Field>
        </form>
      </Dialog>

      {/* Reset User Password Dialog */}
      <Dialog
        open={passwordTarget !== null}
        onOpenChange={(open) => {
          if (!passwordSaving && !open) {
            setPasswordTarget(null)
            setNextPassword('')
          }
        }}
        title={td('mariadb.resetPasswordTitle')}
        description={passwordTarget ? td('mariadb.resetPasswordDesc', { name: passwordTarget.name }) : undefined}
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
        <form id="mariadb-password-form" className="ds-form" onSubmit={(e) => { void handlePasswordSubmit(e) }} noValidate>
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

      {/* Maintenance Check / Repair Report Dialog */}
      <Dialog
        open={maintenanceReport !== null || maintenanceError !== null}
        onOpenChange={(open) => {
          if (!open) {
            setMaintenanceReport(null)
            setMaintenanceError(null)
          }
        }}
        title={td('mariadb.maintenanceTitle', { name: maintenanceReport?.database ?? '' })}
        description={
          maintenanceReport
            ? maintenanceReport.action === 'repair'
              ? td('mariadb.maintenanceRepairDesc', { name: maintenanceReport.database })
              : td('mariadb.maintenanceCheckDesc', { name: maintenanceReport.database })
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
          <p className="m-0 text-[14px] leading-[22px] text-text-2">{td('mariadb.maintenanceNoTables')}</p>
        )}
        {maintenanceReport && maintenanceReport.tables.length > 0 && (
          <div className="max-h-80 overflow-y-auto rounded-card border border-line">
            <table className="ds-table">
              <thead>
                <tr>
                  <th scope="col">{td('common.tables')}</th>
                  <th scope="col">{td('common.engine')}</th>
                  <th scope="col">{td('mariadb.maintenanceResult')}</th>
                  <th scope="col">{td('mariadb.maintenanceMessage')}</th>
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
            ? td('mariadb.privilegesTitle', { user: grantDrawer.user.name, database: grantDrawer.database.name })
            : td('tabs.privileges')
        }
        description={
          grantDrawer
            ? td('mariadb.privilegesDesc', { user: grantDrawer.user.name, database: grantDrawer.database.name })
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

            <Field label={td('common.database')}>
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
              <legend className="text-[13px] font-semibold text-text-2">{td('mariadb.basicPrivileges')}</legend>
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
                {td('mariadb.advancedPrivileges')} ({formatNumber(ADVANCED_MARIADB_PRIVILEGES.length, locale)})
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
        open={trashTarget !== null}
        onOpenChange={(open) => { if (!open) setTrashTarget(null) }}
        title={td('mariadb.trashTitle')}
        description={trashTarget ? td('mariadb.trashDesc', { name: trashTarget.name }) : ''}
        targetLabel={trashTarget?.name}
        confirmLabel={td('mariadb.moveToTrash')}
        destructive
        onConfirm={async () => {
          if (!trashTarget) return
          await trashMariaDbDatabase(trashTarget.id, trashTarget.trashedAt, trashTarget.name)
          pushToast({ title: td('mariadb.trashed', { name: trashTarget.name }), tone: 'ok' })
          await loadWorkspace(false)
        }}
      />

      {/* Restore Confirm */}
      <ConfirmDialog
        open={restoreTarget !== null}
        onOpenChange={(open) => { if (!open) setRestoreTarget(null) }}
        title={td('mariadb.restoreTitle')}
        description={restoreTarget ? td('mariadb.restoreDesc', { name: restoreTarget.name }) : ''}
        targetLabel={restoreTarget?.name}
        confirmLabel={td('mariadb.restore')}
        onConfirm={async () => {
          if (!restoreTarget?.trashedAt) return
          await restoreMariaDbDatabase(restoreTarget.id, restoreTarget.trashedAt, restoreTarget.name)
          pushToast({ title: td('mariadb.restored', { name: restoreTarget.name }), tone: 'ok' })
          await loadWorkspace(false)
        }}
      />

      {/* Purge Confirm */}
      <ConfirmDialog
        open={purgeTarget !== null}
        onOpenChange={(open) => { if (!open) setPurgeTarget(null) }}
        title={td('mariadb.purgeTitle')}
        description={purgeTarget ? td('mariadb.purgeDesc', { name: purgeTarget.name }) : ''}
        targetLabel={purgeTarget?.name}
        requireTypedTarget
        confirmLabel={td('mariadb.purge')}
        destructive
        onConfirm={async () => {
          if (!purgeTarget) return
          await purgeMariaDbDatabase(purgeTarget.id)
          pushToast({ title: td('mariadb.purged', { name: purgeTarget.name }), tone: 'ok' })
          await loadWorkspace(false)
        }}
      />

      {/* Delete User Confirm */}
      <ConfirmDialog
        open={deleteUserTarget !== null}
        onOpenChange={(open) => { if (!open) setDeleteUserTarget(null) }}
        title={td('mariadb.deleteUserTitle')}
        description={deleteUserTarget ? td('mariadb.deleteUserDesc', { name: deleteUserTarget.name }) : ''}
        targetLabel={deleteUserTarget?.name}
        requireTypedTarget
        confirmLabel={td('mariadb.deleteUser')}
        destructive
        onConfirm={async () => {
          if (!deleteUserTarget) return
          await deleteMariaDbUser(deleteUserTarget.id)
          pushToast({ title: td('mariadb.userDeleted', { name: deleteUserTarget.name }), tone: 'ok' })
          await loadWorkspace(false)
        }}
      />
    </div>
  )
}

export default MariaDbPage
