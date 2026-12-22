import { FolderGit2, GitBranch, Play, Plus, RefreshCw, RotateCw, Square, Terminal, Trash2 } from 'lucide-react'
import { useMemo, useState } from 'react'
import { Bdi, IsolatedText } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Card, CardBody, CardHeader } from '../../../components/Card.tsx'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { DataTable, type DataTableColumn } from '../../../components/DataTable.tsx'
import { Dialog } from '../../../components/Dialog.tsx'
import { Drawer } from '../../../components/Drawer.tsx'
import { EmptyState } from '../../../components/EmptyState.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Field } from '../../../components/Field.tsx'
import { FolderPathField } from '../../xpanel/files/FolderPathField.tsx'
import { Input } from '../../../components/Input.tsx'
import { LiveReadState } from '../../../components/LiveReadState.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { Select } from '../../../components/Select.tsx'
import { TableSkeleton } from '../../../components/Skeleton.tsx'
import { StatStrip } from '../../../components/StatStrip.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { Switch } from '../../../components/Switch.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { apiGet, apiPost } from '../../../lib/api-client.ts'
import { formatNumber } from '../../../lib/formatters.ts'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { reasonLabel } from '../../../lib/state-labels.ts'
import {
  ApiErrorBanner,
  FactGrid,
  JobReceiptBanner,
  ServiceStateBadge,
  Tech,
  TimestampCell,
  parseApiFailure,
  useWhmPageMeta,
  type WorkspacePageProps,
} from './shared.tsx'
import { translate } from '../../../lib/i18n.tsx'
import './messages.ts'

/* -------------------------------------------------------------------------- */
/* Application Deployments (Git repositories per account)                     */
/* -------------------------------------------------------------------------- */

interface DeploymentCommitRow {
  readonly hash: string
  readonly at: string
  readonly subject: string
}

interface DeploymentRepoDetail {
  readonly path: string
  readonly branch: string
  readonly head: string | null
  readonly dirty: boolean
  readonly changedFiles: number
  readonly remote: string | null
  readonly commits: readonly DeploymentCommitRow[]
}

interface DeploymentsResponse {
  readonly scope: 'account-git-deployments'
  readonly filesAvailable: boolean
  readonly nativeAvailable: boolean
  readonly accounts: readonly { readonly username: string; readonly gitAllowed: boolean }[]
  readonly selected: null | {
    readonly context: { readonly username: string }
    readonly revision: string
    readonly repositories: readonly string[]
    readonly selected: DeploymentRepoDetail | null
  }
}

export function ApplicationDeploymentsPage(props: WorkspacePageProps) {
  const { locale, pageTitle, breadcrumbs, baseCapability } = useWhmPageMeta(props)
  const { pushToast } = useToast()

  const [chosenAccount, setChosenAccount] = useState('')
  const [inspectingPath, setInspectingPath] = useState<string | null>(null)
  const [pulling, setPulling] = useState(false)
  // The inspected repository is a user-started read; it stays until the account changes.
  const [inspection, setInspection] = useState<DeploymentsResponse | null>(null)

  const { data, loading, error: loadError, reload: load } = useLiveResource(
    (signal) => {
      const qs = chosenAccount ? `?account=${encodeURIComponent(chosenAccount)}` : ''
      return apiGet<DeploymentsResponse>(`/api/server/software/deployments${qs}`, { signal })
    },
    { deps: [chosenAccount] },
  )
  const error = loadError ? parseApiFailure(loadError, locale) : null
  const selectedAccount = chosenAccount || data?.selected?.context.username || data?.accounts[0]?.username || ''
  const setSelectedAccount = (account: string) => {
    setInspection(null)
    setChosenAccount(account)
  }

  const handleInspect = async (repoPath: string) => {
    const account = data?.selected?.context.username ?? selectedAccount
    if (!account) return
    setInspectingPath(repoPath)
    try {
      const updated = await apiPost<DeploymentsResponse>('/api/server/software/deployments/inspect', {
        account,
        path: repoPath,
      })
      setInspection(updated)
    } catch (err) {
      const parsed = parseApiFailure(err, locale)
      pushToast({ tone: 'bad', title: translate(locale, 'xwhmSoftware.project.inspectionFailed'), description: parsed.message })
    } finally {
      setInspectingPath(null)
    }
  }

  const handlePull = async (repo: DeploymentRepoDetail) => {
    if (!inspection?.selected) return
    setPulling(true)
    try {
      const updated = await apiPost<DeploymentsResponse>('/api/server/software/deployments/pull', {
        account: inspection.selected.context.username,
        path: repo.path,
        expectedHead: repo.head ?? '',
        expectedRevision: inspection.selected.revision,
      })
      setInspection(updated)
      void load()
      pushToast({ tone: 'ok', title: translate(locale, 'xwhmSoftware.project.repositoryPulled') })
    } catch (err) {
      const parsed = parseApiFailure(err, locale)
      pushToast({ tone: 'bad', title: translate(locale, 'xwhmSoftware.project.pullFailed'), description: parsed.message })
    } finally {
      setPulling(false)
    }
  }

  const capability = data ? (data.nativeAvailable ? 'verified' : baseCapability) : 'unavailable'
  const repoPaths = data?.selected?.repositories ?? []
  const inspected = inspection?.selected?.selected ?? null

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        subtitle={translate(locale, 'xwhmSoftware.project.inspectPeraccountGitRepositoriesBranch')}
        breadcrumbs={breadcrumbs}
        statusPill={
          <LiveReadState
            state={capability}
            detail={
              data && !data.nativeAvailable
                ? translate(locale, 'xwhmSoftware.project.hostGitDeploymentCapabilityGated')
                : undefined
            }
          />
        }
        primaryAction={{
          label: translate(locale, 'common.refresh'),
          icon: <RefreshCw className="size-4" aria-hidden="true" />,
          onClick: () => void load(),
        }}
      />

      <ApiErrorBanner error={error} onRetry={() => void load()} locale={locale} />

      {loading && !data ? (
        <TableSkeleton rows={5} />
      ) : !data ? null : (
        <>
          <DataTable
            rows={repoPaths.map(path => ({ path }))}
            toolbarExtra={
              <div className="w-56">
                <Select
                  ariaLabel={translate(locale, 'xwhmSoftware.common.account')}
                  value={selectedAccount}
                  onValueChange={setSelectedAccount}
                  placeholder={translate(locale, 'xwhmSoftware.common.selectAccount')}
                  options={data.accounts.map(acc => ({
                    value: acc.username,
                    label: acc.gitAllowed ? acc.username : `${acc.username} (${translate(locale, 'xwhmSoftware.project.gitRestricted')})`,
                  }))}
                />
              </div>
            }
            getRowId={r => r.path}
            getRowLabel={r => r.path}
            emptyTitle={translate(locale, 'xwhmSoftware.project.noGitRepositoriesDiscovered')}
            emptyDescription={translate(locale, 'xwhmSoftware.project.noWorkingTreeRepositoriesFound')}
            columns={[
              {
                id: 'path',
                header: translate(locale, 'xwhmSoftware.project.repositoryPath'),
                mobileRole: 'primary',
                sortValue: r => r.path,
                cell: r => (
                  <div className="flex items-center gap-2">
                    <FolderGit2 className="size-4 text-muted shrink-0" aria-hidden="true" />
                    <Tech>{r.path}</Tech>
                  </div>
                ),
              },
              {
                id: 'actions',
                header: translate(locale, 'common.actions'),
                align: 'end',
                mobileRole: 'actions',
                cell: r => (
                  <Button
                    size="sm"
                    variant="secondary"
                    loading={inspectingPath === r.path}
                    onClick={() => void handleInspect(r.path)}
                  >
                    {translate(locale, 'xwhmSoftware.project.inspect')}
                  </Button>
                ),
              },
            ]}
          />

          {inspected && (
            <Card>
              <CardHeader
                title={<Tech>{inspected.path}</Tech>}
                subtitle={inspected.remote ?? translate(locale, 'xwhmSoftware.project.noRemoteUrlConfigured')}
                actions={
                  <Button
                    size="sm"
                    variant="primary"
                    loading={pulling}
                    disabled={!inspected.head || !data.nativeAvailable}
                    onClick={() => void handlePull(inspected)}
                    leadingIcon={<GitBranch className="size-4" aria-hidden="true" />}
                  >
                    {translate(locale, 'xwhmSoftware.project.pullLatest')}
                  </Button>
                }
              />
              <CardBody className="space-y-6">
                <FactGrid
                  columns={4}
                  items={[
                    { id: 'branch', label: translate(locale, 'xwhmSoftware.project.branch'), value: inspected.branch, technical: true },
                    { id: 'head', label: translate(locale, 'xwhmSoftware.project.headCommit'), value: inspected.head ? inspected.head.slice(0, 12) : '—', technical: true },
                    {
                      id: 'dirty',
                      label: translate(locale, 'xwhmSoftware.project.workingTree'),
                      value: (
                        <StatusBadge
                          tone={inspected.dirty ? 'warn' : 'ok'}
                          label={inspected.dirty ? translate(locale, 'xwhmSoftware.project.dirty') : translate(locale, 'xwhmSoftware.project.clean')}
                        />
                      ),
                    },
                    {
                      id: 'changed',
                      label: translate(locale, 'xwhmSoftware.project.changedFiles'),
                      value: formatNumber(inspected.changedFiles, locale),
                    },
                  ]}
                />

                <DataTable
                  rows={inspected.commits}
                  getRowId={c => c.hash}
                  getRowLabel={c => c.subject}
                  searchable={false}
                  pageSize={10}
                  emptyTitle={translate(locale, 'xwhmSoftware.project.noCommitsRecorded')}
                  columns={[
                    { id: 'hash', header: translate(locale, 'xwhmSoftware.project.commit'), cell: c => <Tech>{c.hash.slice(0, 10)}</Tech> },
                    { id: 'subject', header: translate(locale, 'xwhmSoftware.common.message'), mobileRole: 'primary', cell: c => <span>{c.subject}</span> },
                    { id: 'at', header: translate(locale, 'xwhmSoftware.project.timestamp'), cell: c => <TimestampCell value={c.at} locale={locale} /> },
                  ]}
                />
              </CardBody>
            </Card>
          )}

          <StatStrip
            items={[
              {
                id: 'accounts',
                label: translate(locale, 'xwhmSoftware.project.accounts'),
                value: formatNumber(data.accounts.length, locale),
              },
              {
                id: 'repos',
                label: translate(locale, 'xwhmSoftware.project.repositories'),
                value: formatNumber(repoPaths.length, locale),
              },
              {
                id: 'files',
                label: translate(locale, 'xwhmSoftware.project.fileInspection'),
                value: data.filesAvailable ? translate(locale, 'xwhmSoftware.project.available') : translate(locale, 'common.unavailable'),
                badge: {
                  tone: data.filesAvailable ? 'ok' : 'warn',
                  label: data.filesAvailable ? translate(locale, 'xwhmSoftware.common.ready') : translate(locale, 'xwhmSoftware.project.gated'),
                },
              },
              {
                id: 'native',
                label: translate(locale, 'xwhmSoftware.project.nativeGitAgent'),
                value: data.nativeAvailable ? translate(locale, 'xwhmSoftware.project.available') : translate(locale, 'common.unavailable'),
                badge: {
                  tone: data.nativeAvailable ? 'ok' : 'warn',
                  label: data.nativeAvailable ? translate(locale, 'xwhmSoftware.project.verified') : translate(locale, 'xwhmSoftware.project.gated'),
                },
              },
            ]}
          />
        </>
      )}
    </div>
  )
}

/* -------------------------------------------------------------------------- */
/* Application Projects (Go, Java, Python managed services)                   */
/* -------------------------------------------------------------------------- */

interface AppProjectRow {
  readonly name: string
  readonly runtime: 'go' | 'java'
  readonly jdk?: string | null
  readonly port: number
  readonly domain?: string | null
  readonly path: string
  readonly state: string
}

interface AppProjectsAccountEntry {
  readonly account: string
  readonly revision: string
  readonly domains: readonly { readonly id: string; readonly name: string }[]
  readonly projects: readonly AppProjectRow[]
  readonly environments: readonly { readonly name: string; readonly version: string; readonly state: string }[]
}

interface AppProjectsResponse {
  readonly available: boolean
  readonly python: readonly { readonly version: string; readonly installed: boolean; readonly full?: string }[]
  readonly accounts: readonly AppProjectsAccountEntry[]
}

interface SoftwareCenterRuntimeResponse {
  readonly components?: readonly {
    readonly id: string
    readonly name: string
    readonly state: string
    readonly installed: readonly { readonly name: string; readonly versions: readonly string[] }[]
  }[]
}

interface AppProjectLogResponse {
  readonly lines: readonly string[]
}

export function ApplicationProjectsPage(props: WorkspacePageProps) {
  const { locale, t, pageTitle, breadcrumbs, baseCapability } = useWhmPageMeta(props)
  const { pushToast } = useToast()

  const [chosenAccount, setSelectedAccount] = useState('')

  const [createOpen, setCreateOpen] = useState(false)
  // The revision the dialog opened with, so a concurrent change is refused instead of overwritten.
  const [createRevision, setCreateRevision] = useState('')
  const [projName, setProjName] = useState('')
  const [projRuntime, setProjRuntime] = useState<'go' | 'java'>('go')
  const [projRoot, setProjRoot] = useState('')
  const [projStartup, setProjStartup] = useState('')
  const [projDomainId, setProjDomainId] = useState('__none__')
  const [projPath, setProjPath] = useState('/')
  const [projPort, setProjPort] = useState('')
  const [projOpenPort, setProjOpenPort] = useState(false)
  const [projJdk, setProjJdk] = useState('openjdk-21')
  const [projCommand, setProjCommand] = useState('')
  const [projEnvLines, setProjEnvLines] = useState('')
  const [savingProj, setSavingProj] = useState(false)

  const [startingApp, setStartingApp] = useState<string | null>(null)
  const [pendingAppOp, setPendingAppOp] = useState<{
    readonly name: string
    readonly op: 'app.stop' | 'app.restart' | 'app.remove'
  } | null>(null)

  const [logDrawer, setLogDrawer] = useState<{ readonly name: string; readonly lines: readonly string[] } | null>(null)

  const { data: loaded, loading, error: loadError, reload: loadAll } = useLiveResource(
    async (signal) => {
      const [projectsRes, runtimeRes] = await Promise.all([
        apiGet<AppProjectsResponse>('/api/server/application-projects', { signal }),
        apiGet<SoftwareCenterRuntimeResponse>('/api/server/software-center?page=runtime', { signal }).then(
          value => ({ value, failure: null }),
          (failure: unknown) => ({ value: null, failure }),
        ),
      ])
      return { projects: projectsRes, runtime: runtimeRes.value, runtimeFailure: runtimeRes.failure }
    },
    { topics: ['state', 'job', 'host:services'] },
  )
  const data = loaded?.projects ?? null
  const toolchainComponents = useMemo(
    () => (loaded?.runtime?.components ?? []).filter(c => ['golang', 'openjdk-17', 'openjdk-21'].includes(c.id)),
    [loaded],
  )
  const error = loadError ? parseApiFailure(loadError, locale) : null
  const runtimeError = loaded?.runtimeFailure ? parseApiFailure(loaded.runtimeFailure, locale) : null
  const selectedAccount = chosenAccount || data?.accounts?.[0]?.account || ''

  const activeAccount = useMemo(
    () => (data?.accounts ?? []).find(a => a.account === selectedAccount) ?? data?.accounts?.[0] ?? null,
    [data, selectedAccount],
  )

  const runAppOp = async (op: Record<string, unknown>, successMsg: string) => {
    if (!activeAccount) return
    try {
      await apiPost<AppProjectsResponse>('/api/server/application-projects', {
        account: activeAccount.account,
        op,
      })
      void loadAll()
      pushToast({ tone: 'ok', title: successMsg })
    } catch (err) {
      const parsed = parseApiFailure(err, locale)
      pushToast({ tone: 'bad', title: translate(locale, 'xwhmSoftware.project.operationFailed'), description: parsed.message })
    }
  }

  const handleSaveProject = async () => {
    if (!activeAccount) return
    setSavingProj(true)
    try {
      const env: Record<string, string> = {}
      for (const rawLine of projEnvLines.split('\n')) {
        const line = rawLine.trim()
        if (!line || line.startsWith('#')) continue
        const eq = line.indexOf('=')
        if (eq > 0) {
          env[line.slice(0, eq).trim()] = line.slice(eq + 1).trim()
        }
      }
      await runAppOp(
        {
          op: 'project.save',
          expectedRevision: createRevision,
          app: {
            name: projName.trim(),
            runtime: projRuntime,
            root: projRoot.trim(),
            startup: projStartup.trim(),
            domainId: projDomainId === '__none__' ? '' : projDomainId,
            path: projPath.trim() || '/',
            env,
            port: projPort.trim() ? Number.parseInt(projPort, 10) || null : null,
            openPort: projOpenPort,
            jdk: projRuntime === 'java' ? projJdk : null,
            command: projCommand.trim() ? projCommand.trim() : null,
          },
        },
        translate(locale, 'xwhmSoftware.project.projectNameSaved', { name: projName.trim() }),
      )
      setCreateOpen(false)
    } finally {
      setSavingProj(false)
    }
  }

  const handleOpenLogs = async (appName: string) => {
    if (!activeAccount) return
    try {
      const res = await apiGet<AppProjectLogResponse>(
        `/api/server/application-projects/log?account=${encodeURIComponent(activeAccount.account)}&target=${encodeURIComponent(`app:${appName}`)}`,
      )
      setLogDrawer({ name: appName, lines: res.lines })
    } catch (err) {
      const parsed = parseApiFailure(err, locale)
      pushToast({ tone: 'bad', title: translate(locale, 'xwhmSoftware.project.unableReadLogs'), description: parsed.message })
    }
  }

  const projectColumns: readonly DataTableColumn<AppProjectRow>[] = [
    {
      id: 'name',
      header: translate(locale, 'xwhmSoftware.project.project'),
      mobileRole: 'primary',
      sortValue: r => r.name,
      cell: r => <Tech>{r.name}</Tech>,
    },
    {
      id: 'runtime',
      header: translate(locale, 'xwhmSoftware.project.runtime'),
      mobileRole: 'secondary',
      cell: r => (
        <div className="flex items-center gap-1.5">
          <StatusBadge tone="info" label={r.runtime.toUpperCase()} />
          {r.jdk && <Tech>{r.jdk}</Tech>}
        </div>
      ),
    },
    {
      id: 'route',
      header: translate(locale, 'xwhmSoftware.project.domainPath'),
      cell: r => (
        <span>
          {r.domain ? <Tech>{`${r.domain}${r.path}`}</Tech> : <Tech>{r.path}</Tech>}
        </span>
      ),
    },
    {
      id: 'port',
      header: translate(locale, 'xwhmSoftware.common.port'),
      align: 'end',
      numeric: true,
      cell: r => <Tech>{r.port}</Tech>,
    },
    {
      id: 'state',
      header: translate(locale, 'xwhmSoftware.common.state'),
      mobileRole: 'metric',
      cell: r => <ServiceStateBadge state={r.state} locale={locale} />,
    },
    {
      id: 'actions',
      header: translate(locale, 'common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: r => (
        <div className="flex flex-wrap justify-end gap-1">
          <Button size="sm" variant="ghost" onClick={() => void handleOpenLogs(r.name)}>
            {translate(locale, 'xwhmSoftware.common.logs')}
          </Button>
          {r.state !== 'running' && r.state !== 'active' ? (
            <Button
              size="sm"
              variant="secondary"
              loading={startingApp === r.name}
              disabled={startingApp !== null}
              onClick={() => {
                if (!activeAccount) return
                setStartingApp(r.name)
                void runAppOp(
                  { op: 'app.start', expectedRevision: activeAccount.revision, name: r.name },
                  translate(locale, 'xwhmSoftware.project.startedName', { name: r.name }),
                ).finally(() => setStartingApp(null))
              }}
              leadingIcon={<Play className="size-3.5" aria-hidden="true" />}
            >
              {translate(locale, 'xwhmSoftware.common.start')}
            </Button>
          ) : (
            <>
              <Button
                size="sm"
                variant="secondary"
                onClick={() => setPendingAppOp({ name: r.name, op: 'app.restart' })}
                leadingIcon={<RotateCw className="size-3.5" aria-hidden="true" />}
              >
                {translate(locale, 'xwhmSoftware.common.restart')}
              </Button>
              <Button
                size="sm"
                variant="danger"
                onClick={() => setPendingAppOp({ name: r.name, op: 'app.stop' })}
                leadingIcon={<Square className="size-3.5" aria-hidden="true" />}
              >
                {translate(locale, 'xwhmSoftware.common.stop')}
              </Button>
            </>
          )}
          <Button
            size="sm"
            variant="danger"
            onClick={() => setPendingAppOp({ name: r.name, op: 'app.remove' })}
            leadingIcon={<Trash2 className="size-3.5" aria-hidden="true" />}
          >
            {translate(locale, 'xwhmSoftware.common.remove')}
          </Button>
        </div>
      ),
    },
  ]

  const capability = data ? (data.available ? 'verified' : baseCapability) : 'unavailable'

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        subtitle={translate(locale, 'xwhmSoftware.project.configureSuperviseManagedGoJava')}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state={capability} />}
        primaryAction={{
          label: translate(locale, 'xwhmSoftware.project.newProject'),
          icon: <Plus className="size-4" aria-hidden="true" />,
          disabled: !activeAccount || !data?.available,
          onClick: () => {
            setProjName('')
            setProjRoot('')
            setProjStartup('')
            setProjDomainId('__none__')
            setProjPath('/')
            setProjPort('')
            setProjOpenPort(false)
            setProjCommand('')
            setProjEnvLines('')
            setCreateRevision(activeAccount?.revision ?? '')
            setCreateOpen(true)
          },
        }}
        secondaryActions={[
          {
            id: 'refresh',
            label: translate(locale, 'common.refresh'),
            icon: <RefreshCw className="size-4" aria-hidden="true" />,
            onSelect: () => void loadAll(),
          },
        ]}
      />

      <ApiErrorBanner error={error} onRetry={() => void loadAll()} locale={locale} />

      {loading && !data ? (
        <TableSkeleton rows={5} />
      ) : !data ? null : (
        <>
          {activeAccount ? (
            <>
              <DataTable
                rows={activeAccount.projects ?? []}
                columns={projectColumns}
                getRowId={p => p.name}
                getRowLabel={p => p.name}
                toolbarExtra={
                  <Select
                    ariaLabel={translate(locale, 'xwhmSoftware.project.hostingAccount')}
                    value={activeAccount.account}
                    onValueChange={setSelectedAccount}
                    options={(data.accounts ?? []).map(a => ({
                      value: a.account,
                      label: `${a.account} (${formatNumber((a.projects ?? []).length, locale)})`,
                      technical: true,
                    }))}
                  />
                }
                emptyTitle={translate(locale, 'xwhmSoftware.project.noApplicationProjectsConfigured')}
                emptyDescription={translate(locale, 'xwhmSoftware.project.createGoJavaApplicationService')}
              />

              {(activeAccount.environments ?? []).length > 0 && (
                <DataTable
                  rows={activeAccount.environments ?? []}
                  getRowId={e => `${e.name}-${e.version}`}
                  getRowLabel={e => e.name}
                  searchable={false}
                  columns={[
                    { id: 'name', header: translate(locale, 'xwhmSoftware.common.environment'), mobileRole: 'primary', cell: e => <Tech>{e.name}</Tech> },
                    { id: 'ver', header: translate(locale, 'xwhmSoftware.common.version'), cell: e => <Tech>{e.version}</Tech> },
                    { id: 'state', header: translate(locale, 'xwhmSoftware.common.state'), cell: e => <ServiceStateBadge state={e.state} locale={locale} /> },
                  ]}
                />
              )}
            </>
          ) : (
            <EmptyState title={translate(locale, 'xwhmSoftware.project.noAccountsReturned')} />
          )}

          <Card>
            <CardHeader title={translate(locale, 'xwhmSoftware.project.hostApplicationToolchains')} />
            <CardBody className="space-y-4">
              {runtimeError && (
                <ErrorState
                  tone="warn"
                  title={t('states.partialDataTitle')}
                  message={runtimeError.message}
                  unknownOutcome={runtimeError.unknownOutcome}
                  onRetry={() => void loadAll()}
                />
              )}
              <div className="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-4 gap-4">
                {toolchainComponents.map(comp => (
                  <div key={comp.id} className="rounded-card border border-line bg-subtle p-3 space-y-1.5">
                    <div className="flex items-center justify-between gap-2">
                      <span className="font-medium text-text">{comp.name}</span>
                      <ServiceStateBadge state={comp.state} locale={locale} />
                    </div>
                    <div className="text-[12px] text-muted"><Tech>{comp.installed[0]?.versions[0] ?? '—'}</Tech></div>
                  </div>
                ))}
                <div className="rounded-card border border-line bg-subtle p-3 space-y-1.5">
                  <div className="flex items-center justify-between gap-2">
                    <span className="font-medium text-text">Python</span>
                    <StatusBadge
                      tone={(data.python ?? []).some(p => p.installed) ? 'ok' : 'neutral'}
                      label={formatNumber((data.python ?? []).filter(p => p.installed).length, locale)}
                    />
                  </div>
                  <div className="text-[12px] text-muted">
                    <Tech>{(data.python ?? []).filter(p => p.installed).map(p => p.version).join(', ') || '—'}</Tech>
                  </div>
                </div>
              </div>
            </CardBody>
          </Card>
        </>
      )}

      <Dialog
        open={createOpen}
        onOpenChange={setCreateOpen}
        title={translate(locale, 'xwhmSoftware.project.saveApplicationProject')}
        footer={
          <div className="flex justify-end gap-2">
            <Button variant="ghost" onClick={() => setCreateOpen(false)}>{translate(locale, 'common.cancel')}</Button>
            <Button
              variant="primary"
              loading={savingProj}
              disabled={!projName.trim() || !projRoot.trim() || !projStartup.trim()}
              onClick={() => void handleSaveProject()}
            >
              {translate(locale, 'xwhmSoftware.project.saveProject')}
            </Button>
          </div>
        }
      >
        <div className="space-y-4">
          <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
            <Field label={translate(locale, 'xwhmSoftware.project.projectName')} required>
              {({ id, describedBy }) => <Input id={id} aria-describedby={describedBy} technicalLtr value={projName} onChange={e => setProjName(e.target.value)} placeholder="api-service" />}
            </Field>
            <Field label={translate(locale, 'xwhmSoftware.project.runtime')} required>
              {({ id, describedBy }) => (
                <Select
                  id={id}
                  ariaDescribedBy={describedBy}
                  value={projRuntime}
                  onValueChange={v => setProjRuntime(v === 'java' ? 'java' : 'go')}
                  options={[
                    { value: 'go', label: 'Go' },
                    { value: 'java', label: 'Java' },
                  ]}
                />
              )}
            </Field>
            <FolderPathField
              label={translate(locale, 'xwhmSoftware.project.applicationRoot')}
              value={projRoot}
              onChange={setProjRoot}
              account={activeAccount?.account ?? ''}
              placeholder="apps/api"
              required
            />
            <FolderPathField
              label={translate(locale, 'xwhmSoftware.project.startupBinaryJar')}
              value={projStartup}
              onChange={setProjStartup}
              expect="file"
              account={activeAccount?.account ?? ''}
              siteRoot={projRoot.trim()}
              placeholder="server"
              required
            />
            <Field label={translate(locale, 'xwhmSoftware.project.domainBinding')}>
              {({ id, describedBy }) => (
                <Select
                  id={id}
                  ariaDescribedBy={describedBy}
                  value={projDomainId}
                  onValueChange={setProjDomainId}
                  options={[
                    { value: '__none__', label: translate(locale, 'xwhmSoftware.project.noneInternalOnly') },
                    ...(activeAccount?.domains ?? []).map(d => ({ value: d.id, label: d.name })),
                  ]}
                />
              )}
            </Field>
            <Field label={translate(locale, 'xwhmSoftware.project.mountPath')}>
              {({ id, describedBy }) => <Input id={id} aria-describedby={describedBy} technicalLtr value={projPath} onChange={e => setProjPath(e.target.value)} placeholder="/" />}
            </Field>
            <Field label={translate(locale, 'xwhmSoftware.common.port')}>
              {({ id, describedBy }) => <Input id={id} aria-describedby={describedBy} technicalLtr type="number" min={20000} max={29999} value={projPort} onChange={e => setProjPort(e.target.value)} />}
            </Field>
            {projRuntime === 'java' && (
              <Field label={translate(locale, 'xwhmSoftware.project.jdkVersion')}>
                {({ id, describedBy }) => (
                  <Select
                    id={id}
                    ariaDescribedBy={describedBy}
                    value={projJdk}
                    onValueChange={setProjJdk}
                    options={[
                      { value: 'openjdk-21', label: 'OpenJDK 21' },
                      { value: 'openjdk-17', label: 'OpenJDK 17' },
                    ]}
                  />
                )}
              </Field>
            )}
          </div>
          <Field label={translate(locale, 'xwhmSoftware.project.customCommandArgumentsOptional')}>
            {({ id, describedBy }) => <Input id={id} aria-describedby={describedBy} technicalLtr value={projCommand} onChange={e => setProjCommand(e.target.value)} />}
          </Field>
          <Field label={translate(locale, 'xwhmSoftware.project.environmentVariablesKeyValuePer')}>
            {({ id, describedBy }) => (
              <textarea
                id={id}
                aria-describedby={describedBy}
                dir="ltr"
                rows={3}
                className="ds-input font-mono text-[13px] min-h-[80px] py-2"
                value={projEnvLines}
                onChange={e => setProjEnvLines(e.target.value)}
              />
            )}
          </Field>
          <Switch
            checked={projOpenPort}
            onCheckedChange={setProjOpenPort}
            label={translate(locale, 'xwhmSoftware.project.exposeListenerPortBeyondLoopback')}
          />
        </div>
      </Dialog>

      <ConfirmDialog
        reversible={false}
        open={Boolean(pendingAppOp)}
        onOpenChange={open => {
          if (!open) setPendingAppOp(null)
        }}
        title={
          pendingAppOp?.op === 'app.remove'
            ? translate(locale, 'xwhmSoftware.project.removeApplication')
            : pendingAppOp?.op === 'app.stop'
              ? translate(locale, 'xwhmSoftware.project.stopApplication')
              : translate(locale, 'xwhmSoftware.project.restartApplication')
        }
        description={
          pendingAppOp?.op === 'app.remove'
            ? translate(locale, 'xwhmSoftware.project.applicationStopsSettingsDeletedFiles')
            : pendingAppOp?.op === 'app.stop'
              ? translate(locale, 'xwhmSoftware.project.visitorsCannotReachUntilStart')
              : translate(locale, 'xwhmSoftware.project.offlineMomentWhileRestarts')
        }
        confirmLabel={
          pendingAppOp?.op === 'app.remove'
            ? translate(locale, 'xwhmSoftware.common.remove')
            : pendingAppOp?.op === 'app.stop'
              ? translate(locale, 'xwhmSoftware.common.stop')
              : translate(locale, 'xwhmSoftware.common.restart')
        }
        targetLabel={pendingAppOp?.name ?? ''}
        destructive={pendingAppOp?.op === 'app.remove' || pendingAppOp?.op === 'app.stop'}
        onConfirm={async () => {
          if (!pendingAppOp || !activeAccount) return
          await runAppOp(
            { op: pendingAppOp.op, expectedRevision: activeAccount.revision, name: pendingAppOp.name },
            translate(locale, 'xwhmSoftware.project.executedOpName', {
              op: pendingAppOp.op,
              name: pendingAppOp.name,
            }),
          )
          setPendingAppOp(null)
        }}
      />

      <Drawer
        open={Boolean(logDrawer)}
        onOpenChange={open => {
          if (!open) setLogDrawer(null)
        }}
        title={logDrawer ? logDrawer.name : translate(locale, 'xwhmSoftware.project.projectLogs')}
      >
        {logDrawer && (
          <div className="space-y-2">
            <div className="flex items-center gap-2 text-[13px] text-muted">
              <Terminal className="size-4" aria-hidden="true" />
              <span>{translate(locale, 'xwhmSoftware.project.serviceOutput')}</span>
            </div>
            <pre dir="ltr" className="rounded-card border border-line bg-sunken p-3 text-[12px] leading-[18px] font-mono overflow-x-auto max-h-[420px]">
              {logDrawer.lines.length > 0 ? logDrawer.lines.join('\n') : translate(locale, 'xwhmSoftware.common.noLogLinesReturned')}
            </pre>
          </div>
        )}
      </Drawer>
    </div>
  )
}

/* -------------------------------------------------------------------------- */
/* Composer (PHP Dependency Management)                                       */
/* -------------------------------------------------------------------------- */

interface ComposerProjectItem {
  readonly selector: string
  readonly domain: string
  readonly account: string
  readonly directory: string
  readonly phpVersion: string | null
}

interface ComposerPackageRow {
  readonly name: string
  readonly requirement: string | null
  readonly locked: string | null
  readonly installed: string | null
  readonly development: boolean
}

interface ComposerWorkspaceResponse {
  readonly scope: 'saved-site-document-roots'
  readonly observedAt: string
  readonly binary: {
    readonly state: 'read' | 'unavailable'
    readonly executable: string
    readonly version: string | null
  }
  readonly projects: readonly ComposerProjectItem[]
  readonly selected: null | {
    readonly selector: string
    readonly state: 'read' | 'missing' | 'unavailable'
    readonly reason: string | null
    readonly manifest: boolean
    readonly lock: boolean
    readonly vendor: boolean
    readonly lockMatch: boolean
    readonly packages: readonly ComposerPackageRow[]
  }
  readonly actions: {
    readonly install: boolean
    readonly update: boolean
    readonly mirror: boolean
    readonly reason: string | null
  }
}

interface ComposerPreviewResponse {
  readonly review: {
    readonly state: 'ready'
    readonly action: 'install' | 'update'
    readonly domainId: string
    readonly domain: string
    readonly account: string
    readonly phpVersion: string | null
    readonly expectedRevision: string
    readonly reviewFingerprint: string
    readonly graphDigest: string
    readonly lockDigest: string | null
    readonly packages: readonly { readonly name: string; readonly version: string; readonly development: boolean }[]
  }
}

interface ComposerApplyResponse {
  readonly job: { readonly id: string; readonly kind: string }
}

interface JobLogResponse {
  readonly content?: string
  readonly log?: string
}

export function ComposerPage(props: WorkspacePageProps) {
  const { locale, t, pageTitle, breadcrumbs, baseCapability } = useWhmPageMeta(props)
  const { pushToast } = useToast()

  const [chosenSelector, setSelectedSelector] = useState('')
  const [mirrorUrl, setMirrorUrl] = useState('')
  const [phpOverride, setPhpOverride] = useState('')

  const [previewingAction, setPreviewingAction] = useState<'install' | 'update' | null>(null)
  const [previewReview, setPreviewReview] = useState<ComposerPreviewResponse['review'] | null>(null)
  const [applying, setApplying] = useState(false)
  const [receipt, setReceipt] = useState<{ readonly id: string; readonly message: string } | null>(null)
  const [jobLogText, setJobLogText] = useState<string | null>(null)

  const { data, loading, error: loadError, reload: load } = useLiveResource(
    (signal) => {
      const qs = chosenSelector ? `?domainId=${encodeURIComponent(chosenSelector)}` : ''
      return apiGet<ComposerWorkspaceResponse>(`/api/server/composer${qs}`, { signal })
    },
    { deps: [chosenSelector] },
  )
  const error = loadError ? parseApiFailure(loadError, locale) : null
  const selectedSelector = chosenSelector || data?.selected?.selector || data?.projects[0]?.selector || ''

  const handlePreview = async (action: 'install' | 'update') => {
    const domainId = data?.selected?.selector ?? selectedSelector
    if (!domainId) return
    setPreviewingAction(action)
    try {
      const res = await apiPost<ComposerPreviewResponse>('/api/server/composer/jobs/preview', {
        action,
        domainId,
        mirror: data?.actions.mirror && mirrorUrl.trim() ? mirrorUrl.trim() : null,
        phpVersion: phpOverride.trim() ? phpOverride.trim() : null,
      })
      setPreviewReview(res.review)
    } catch (err) {
      const parsed = parseApiFailure(err, locale)
      pushToast({ tone: 'bad', title: translate(locale, 'xwhmSoftware.project.previewRefused'), description: parsed.message })
    } finally {
      setPreviewingAction(null)
    }
  }

  const handleApply = async () => {
    if (!previewReview) return
    setApplying(true)
    try {
      const res = await apiPost<ComposerApplyResponse>('/api/server/composer/jobs/apply', {
        action: previewReview.action,
        domainId: previewReview.domainId,
        mirror: data?.actions.mirror && mirrorUrl.trim() ? mirrorUrl.trim() : null,
        phpVersion: previewReview.phpVersion,
        expectedRevision: previewReview.expectedRevision,
        reviewFingerprint: previewReview.reviewFingerprint,
      })
      setReceipt({
        id: res.job.id,
        message: translate(locale, 'xwhmSoftware.project.composerActionQueuedDomain', {
          action: previewReview.action,
          domain: previewReview.domain,
        }),
      })
      pushToast({ tone: 'ok', title: translate(locale, 'xwhmSoftware.project.composerJobQueued') })
      setPreviewReview(null)
      await load()
    } catch (err) {
      const parsed = parseApiFailure(err, locale)
      pushToast({ tone: 'bad', title: translate(locale, 'xwhmSoftware.project.applyRefused'), description: parsed.message })
    } finally {
      setApplying(false)
    }
  }

  const inspectJobLog = async (jobId: string) => {
    try {
      const logRes = await apiGet<JobLogResponse>(`/api/jobs/${encodeURIComponent(jobId)}/log?offset=0&limit=65536`)
      setJobLogText(logRes.content ?? logRes.log ?? '')
    } catch (err) {
      const parsed = parseApiFailure(err, locale)
      pushToast({ tone: 'bad', title: translate(locale, 'xwhmSoftware.project.unableReadJobLog'), description: parsed.message })
    }
  }

  const packageColumns: readonly DataTableColumn<ComposerPackageRow>[] = [
    {
      id: 'name',
      header: translate(locale, 'xwhmSoftware.common.package'),
      mobileRole: 'primary',
      sortValue: p => p.name,
      cell: p => (
        <div className="flex flex-wrap items-center gap-2">
          <Tech>{p.name}</Tech>
          {p.development && <StatusBadge tone="neutral" label="dev" />}
        </div>
      ),
    },
    {
      id: 'req',
      header: translate(locale, 'xwhmSoftware.project.constraint'),
      cell: p => p.requirement ? <Tech>{p.requirement}</Tech> : '—',
    },
    {
      id: 'locked',
      header: translate(locale, 'xwhmSoftware.project.locked'),
      cell: p => p.locked ? <Tech>{p.locked}</Tech> : '—',
    },
    {
      id: 'installed',
      header: translate(locale, 'xwhmSoftware.common.installed'),
      mobileRole: 'metric',
      cell: p => p.installed ? <Tech>{p.installed}</Tech> : <span className="text-muted">—</span>,
    },
  ]

  const capability = data
    ? data.binary.state === 'read' && (data.actions.install || data.actions.update)
      ? 'verified'
      : baseCapability
    : 'unavailable'

  const selectedProject = data?.projects.find(p => p.selector === (data.selected?.selector ?? selectedSelector))
  const canPreview = (action: 'install' | 'update') => Boolean(data?.actions[action] && data.selected && previewingAction === null)

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={
          <LiveReadState
            state={capability}
            detail={reasonLabel(locale, data?.actions.reason ?? data?.selected?.reason)}
          />
        }
        primaryAction={{
          label: translate(locale, 'xwhmSoftware.project.previewUpdate'),
          onClick: () => void handlePreview('update'),
          disabled: !canPreview('update'),
        }}
        secondaryActions={[
          {
            id: 'preview-install',
            label: translate(locale, 'xwhmSoftware.project.previewInstall'),
            disabled: !canPreview('install'),
            onSelect: () => void handlePreview('install'),
          },
          {
            id: 'refresh',
            label: translate(locale, 'common.refresh'),
            icon: <RefreshCw className="size-4" aria-hidden="true" />,
            onSelect: () => void load(),
          },
        ]}
      />

      <ApiErrorBanner error={error} onRetry={() => void load()} locale={locale} />
      {receipt && (
        <div className="space-y-2">
          <JobReceiptBanner jobId={receipt.id} message={receipt.message} locale={locale} />
          <Button size="sm" variant="ghost" onClick={() => void inspectJobLog(receipt.id)}>
            {translate(locale, 'xwhmSoftware.project.inspectJobLog')}
          </Button>
        </div>
      )}

      {loading && !data ? (
        <TableSkeleton rows={6} />
      ) : !data ? null : (
        <div className="space-y-6">
          <Card>
            <CardHeader
              title={translate(locale, 'xwhmSoftware.project.targetSiteDocumentRoot')}
              subtitle={selectedProject ? <Bdi className="block font-mono">{`${selectedProject.account} · ${selectedProject.directory}`}</Bdi> : undefined}
            />
            <CardBody className="space-y-6">
              <FactGrid
                columns={4}
                items={[
                  {
                    id: 'bin',
                    label: translate(locale, 'xwhmSoftware.project.composerBinary'),
                    value: (
                      <div className="space-y-2">
                        <StatusBadge
                          tone={data.binary.state === 'read' ? 'ok' : 'bad'}
                          label={data.binary.state === 'read' ? translate(locale, 'xwhmSoftware.common.ready') : translate(locale, 'xwhmSoftware.project.missing')}
                        />
                        <div>
                          {data.binary.version
                            ? <Tech>{data.binary.version}</Tech>
                            : data.binary.state === 'read' ? t('common.unknown') : t('common.unavailable')}
                        </div>
                        <Bdi className="block font-mono text-[12px] leading-[18px] text-muted">{data.binary.executable}</Bdi>
                      </div>
                    ),
                  },
                  {
                    id: 'sites',
                    label: translate(locale, 'xwhmSoftware.project.composerSites'),
                    value: formatNumber(data.projects.length, locale),
                  },
                  {
                    id: 'lock',
                    label: translate(locale, 'xwhmSoftware.project.manifestLock'),
                    value: data.selected ? (
                      <div className="space-y-2">
                        <StatusBadge
                          tone={data.selected.lockMatch ? 'ok' : 'warn'}
                          label={data.selected.lockMatch ? translate(locale, 'xwhmSoftware.project.sync') : translate(locale, 'xwhmSoftware.project.drift')}
                        />
                        <div><Tech>{`${data.selected.manifest ? 'json' : '—'} / ${data.selected.lock ? 'lock' : '—'}`}</Tech></div>
                      </div>
                    ) : '—',
                  },
                  {
                    id: 'vendor',
                    label: translate(locale, 'xwhmSoftware.project.vendorDirectory'),
                    value: data.selected
                      ? data.selected.vendor
                        ? translate(locale, 'xwhmSoftware.project.present')
                        : translate(locale, 'xwhmSoftware.project.absent')
                      : '—',
                  },
                ]}
              />
              <div className="grid grid-cols-1 lg:grid-cols-3 gap-4 items-start">
                <Field label={translate(locale, 'xwhmSoftware.common.site')}>
                  {({ id, describedBy }) => (
                    <Select
                      id={id}
                      ariaDescribedBy={describedBy}
                      value={data.selected?.selector ?? selectedSelector}
                      onValueChange={setSelectedSelector}
                      placeholder={translate(locale, 'xwhmSoftware.project.selectSite')}
                      options={data.projects.map(p => ({
                        value: p.selector,
                        label: `${p.domain} (${p.account})`,
                        technical: true,
                      }))}
                    />
                  )}
                </Field>
                <Field label={translate(locale, 'xwhmSoftware.project.phpVersionOverrideOptional')}>
                  {({ id, describedBy }) => (
                    <Input
                      id={id}
                      aria-describedby={describedBy}
                      technicalLtr
                      value={phpOverride}
                      onChange={e => setPhpOverride(e.target.value)}
                      placeholder={selectedProject?.phpVersion ?? '8.3'}
                    />
                  )}
                </Field>
                <Field label={translate(locale, 'xwhmSoftware.project.repositoryMirrorUrlOptional')}>
                  {({ id, describedBy }) => (
                    <Input
                      id={id}
                      aria-describedby={describedBy}
                      technicalLtr
                      disabled={!data.actions.mirror}
                      value={mirrorUrl}
                      onChange={e => setMirrorUrl(e.target.value)}
                      placeholder="https://packagist.org"
                    />
                  )}
                </Field>
              </div>
            </CardBody>
          </Card>

          <div className="min-w-0">
            {data.selected ? (
              <DataTable
                rows={data.selected.packages}
                columns={packageColumns}
                getRowId={p => p.name}
                getRowLabel={p => p.name}
                searchPlaceholder={translate(locale, 'xwhmSoftware.project.filterComposerPackages')}
                searchMatcher={(p, q) => p.name.toLowerCase().includes(q)}
                emptyTitle={translate(locale, 'xwhmSoftware.project.noPackagesListed')}
                emptyDescription={reasonLabel(locale, data.selected.reason)}
              />
            ) : (
              <EmptyState
                title={translate(locale, 'xwhmSoftware.project.noComposerSiteSelected')}
                description={
                  <IsolatedText
                    text={translate(locale, 'xwhmSoftware.project.addComposerJsonManifestInside')}
                    tokens={['composer.json']}
                  />
                }
              />
            )}
          </div>
        </div>
      )}

      <Dialog
        open={Boolean(previewReview)}
        onOpenChange={open => {
          if (!open) setPreviewReview(null)
        }}
        title={translate(locale, 'xwhmSoftware.project.reviewComposerPlan')}
        description={previewReview ? `${previewReview.action} · ${previewReview.domain}` : undefined}
        footer={
          <div className="flex justify-end gap-2">
            <Button variant="ghost" onClick={() => setPreviewReview(null)}>{translate(locale, 'common.cancel')}</Button>
            <Button variant="primary" loading={applying} onClick={() => void handleApply()}>
              {translate(locale, 'xwhmSoftware.project.applyJob')}
            </Button>
          </div>
        }
      >
        {previewReview && (
          <div className="space-y-4">
            <FactGrid
              columns={2}
              items={[
                { id: 'action', label: translate(locale, 'xwhmSoftware.project.action'), value: previewReview.action, technical: true },
                { id: 'php', label: translate(locale, 'xwhmSoftware.project.phpVersion'), value: previewReview.phpVersion ?? '—', technical: true },
                { id: 'fp', label: translate(locale, 'xwhmSoftware.project.reviewFingerprint'), value: previewReview.reviewFingerprint.slice(0, 16), technical: true },
                { id: 'graph', label: translate(locale, 'xwhmSoftware.project.graphDigest'), value: previewReview.graphDigest.slice(0, 16), technical: true },
              ]}
            />
            <DataTable
              rows={previewReview.packages}
              getRowId={p => p.name}
              getRowLabel={p => p.name}
              searchable={false}
              pageSize={10}
              columns={[
                { id: 'name', header: translate(locale, 'xwhmSoftware.common.package'), mobileRole: 'primary', cell: p => <Tech>{p.name}</Tech> },
                { id: 'version', header: translate(locale, 'xwhmSoftware.project.resolvedVersion'), cell: p => <Tech>{p.version}</Tech> },
                { id: 'dev', header: translate(locale, 'xwhmSoftware.common.group'), cell: p => p.development ? 'dev' : 'prod' },
              ]}
            />
          </div>
        )}
      </Dialog>

      <Drawer
        open={jobLogText !== null}
        onOpenChange={open => {
          if (!open) setJobLogText(null)
        }}
        title={translate(locale, 'xwhmSoftware.project.composerJobLog')}
      >
        <pre dir="ltr" className="rounded-card border border-line bg-sunken p-3 text-[12px] leading-[18px] font-mono overflow-x-auto max-h-[460px]">
          {jobLogText || translate(locale, 'xwhmSoftware.project.noOutputRecordedYet')}
        </pre>
      </Drawer>
    </div>
  )
}
