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
  bi,
  biTpl,
  parseApiFailure,
  useWhmPageMeta,
  type WorkspacePageProps,
} from './shared.tsx'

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
      pushToast({ tone: 'bad', title: bi(locale, 'Inspection failed', 'فشل الفحص'), description: parsed.message })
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
      pushToast({ tone: 'ok', title: bi(locale, 'Repository pulled', 'تم سحب المستودع') })
    } catch (err) {
      const parsed = parseApiFailure(err, locale)
      pushToast({ tone: 'bad', title: bi(locale, 'Pull failed', 'فشل السحب'), description: parsed.message })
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
        subtitle={bi(
          locale,
          'Inspect per-account Git repositories, branch status, commit history, and pull remote updates.',
          'فحص مستودعات Git لكل حساب وحالة الفروع وسجل الإيداعات وسحب التحديثات البعيدة.',
        )}
        breadcrumbs={breadcrumbs}
        statusPill={
          <LiveReadState
            state={capability}
            detail={
              data && !data.nativeAvailable
                ? bi(locale, 'Host Git deployment capability is gated', 'قدرة النشر عبر Git مقيدة على الخادم')
                : undefined
            }
          />
        }
        primaryAction={{
          label: bi(locale, 'Refresh', 'تحديث'),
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
                  ariaLabel={bi(locale, 'Account', 'الحساب')}
                  value={selectedAccount}
                  onValueChange={setSelectedAccount}
                  placeholder={bi(locale, 'Select an account', 'اختر حساباً')}
                  options={data.accounts.map(acc => ({
                    value: acc.username,
                    label: acc.gitAllowed ? acc.username : `${acc.username} (${bi(locale, 'Git restricted', 'Git مقيد')})`,
                  }))}
                />
              </div>
            }
            getRowId={r => r.path}
            getRowLabel={r => r.path}
            emptyTitle={bi(locale, 'No Git repositories discovered', 'لم يتم اكتشاف مستودعات Git')}
            emptyDescription={bi(
              locale,
              'No working tree repositories were found under the selected account.',
              'لم يتم العثور على مستودعات عمل ضمن الحساب المحدد.',
            )}
            columns={[
              {
                id: 'path',
                header: bi(locale, 'Repository Path', 'مسار المستودع'),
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
                header: bi(locale, 'Actions', 'إجراءات'),
                align: 'end',
                mobileRole: 'actions',
                cell: r => (
                  <Button
                    size="sm"
                    variant="secondary"
                    loading={inspectingPath === r.path}
                    onClick={() => void handleInspect(r.path)}
                  >
                    {bi(locale, 'Inspect', 'فحص')}
                  </Button>
                ),
              },
            ]}
          />

          {inspected && (
            <Card>
              <CardHeader
                title={<Tech>{inspected.path}</Tech>}
                subtitle={inspected.remote ?? bi(locale, 'No remote URL configured', 'لم يتم تكوين عنوان مستودع بعيد')}
                actions={
                  <Button
                    size="sm"
                    variant="primary"
                    loading={pulling}
                    disabled={!inspected.head || !data.nativeAvailable}
                    onClick={() => void handlePull(inspected)}
                    leadingIcon={<GitBranch className="size-4" aria-hidden="true" />}
                  >
                    {bi(locale, 'Pull Latest', 'سحب آخر تحديث')}
                  </Button>
                }
              />
              <CardBody className="space-y-6">
                <FactGrid
                  columns={4}
                  items={[
                    { id: 'branch', label: bi(locale, 'Branch', 'الفرع'), value: inspected.branch, technical: true },
                    { id: 'head', label: bi(locale, 'HEAD Commit', 'إيداع HEAD'), value: inspected.head ? inspected.head.slice(0, 12) : '—', technical: true },
                    {
                      id: 'dirty',
                      label: bi(locale, 'Working Tree', 'شجرة العمل'),
                      value: (
                        <StatusBadge
                          tone={inspected.dirty ? 'warn' : 'ok'}
                          label={inspected.dirty ? bi(locale, 'Dirty', 'معدل') : bi(locale, 'Clean', 'نظيف')}
                        />
                      ),
                    },
                    {
                      id: 'changed',
                      label: bi(locale, 'Changed Files', 'الملفات المعدلة'),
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
                  emptyTitle={bi(locale, 'No commits recorded', 'لا توجد إيداعات مسجلة')}
                  columns={[
                    { id: 'hash', header: bi(locale, 'Commit', 'الإيداع'), cell: c => <Tech>{c.hash.slice(0, 10)}</Tech> },
                    { id: 'subject', header: bi(locale, 'Message', 'الرسالة'), mobileRole: 'primary', cell: c => <span>{c.subject}</span> },
                    { id: 'at', header: bi(locale, 'Timestamp', 'الوقت'), cell: c => <TimestampCell value={c.at} locale={locale} /> },
                  ]}
                />
              </CardBody>
            </Card>
          )}

          <StatStrip
            items={[
              {
                id: 'accounts',
                label: bi(locale, 'Accounts', 'الحسابات'),
                value: formatNumber(data.accounts.length, locale),
              },
              {
                id: 'repos',
                label: bi(locale, 'Repositories', 'المستودعات'),
                value: formatNumber(repoPaths.length, locale),
              },
              {
                id: 'files',
                label: bi(locale, 'File Inspection', 'فحص الملفات'),
                value: data.filesAvailable ? bi(locale, 'Available', 'متاح') : bi(locale, 'Unavailable', 'غير متاح'),
                badge: {
                  tone: data.filesAvailable ? 'ok' : 'warn',
                  label: data.filesAvailable ? bi(locale, 'Ready', 'جاهز') : bi(locale, 'Gated', 'مقيد'),
                },
              },
              {
                id: 'native',
                label: bi(locale, 'Native Git Agent', 'وكيل Git الأصلي'),
                value: data.nativeAvailable ? bi(locale, 'Available', 'متاح') : bi(locale, 'Unavailable', 'غير متاح'),
                badge: {
                  tone: data.nativeAvailable ? 'ok' : 'warn',
                  label: data.nativeAvailable ? bi(locale, 'Verified', 'موثق') : bi(locale, 'Gated', 'مقيد'),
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
      pushToast({ tone: 'bad', title: bi(locale, 'Operation failed', 'فشلت العملية'), description: parsed.message })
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
        biTpl(locale, 'Project {name} saved.', 'تم حفظ المشروع {name}.', { name: projName.trim() }),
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
      pushToast({ tone: 'bad', title: bi(locale, 'Unable to read logs', 'تعذر قراءة السجلات'), description: parsed.message })
    }
  }

  const projectColumns: readonly DataTableColumn<AppProjectRow>[] = [
    {
      id: 'name',
      header: bi(locale, 'Project', 'المشروع'),
      mobileRole: 'primary',
      sortValue: r => r.name,
      cell: r => <Tech>{r.name}</Tech>,
    },
    {
      id: 'runtime',
      header: bi(locale, 'Runtime', 'بيئة التشغيل'),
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
      header: bi(locale, 'Domain & Path', 'النطاق والمسار'),
      cell: r => (
        <span>
          {r.domain ? <Tech>{`${r.domain}${r.path}`}</Tech> : <Tech>{r.path}</Tech>}
        </span>
      ),
    },
    {
      id: 'port',
      header: bi(locale, 'Port', 'المنفذ'),
      align: 'end',
      numeric: true,
      cell: r => <Tech>{r.port}</Tech>,
    },
    {
      id: 'state',
      header: bi(locale, 'State', 'الحالة'),
      mobileRole: 'metric',
      cell: r => <ServiceStateBadge state={r.state} locale={locale} />,
    },
    {
      id: 'actions',
      header: bi(locale, 'Actions', 'إجراءات'),
      align: 'end',
      mobileRole: 'actions',
      cell: r => (
        <div className="flex flex-wrap justify-end gap-1">
          <Button size="sm" variant="ghost" onClick={() => void handleOpenLogs(r.name)}>
            {bi(locale, 'Logs', 'السجلات')}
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
                  biTpl(locale, 'Started {name}', 'تم تشغيل {name}', { name: r.name }),
                ).finally(() => setStartingApp(null))
              }}
              leadingIcon={<Play className="size-3.5" aria-hidden="true" />}
            >
              {bi(locale, 'Start', 'تشغيل')}
            </Button>
          ) : (
            <>
              <Button
                size="sm"
                variant="secondary"
                onClick={() => setPendingAppOp({ name: r.name, op: 'app.restart' })}
                leadingIcon={<RotateCw className="size-3.5" aria-hidden="true" />}
              >
                {bi(locale, 'Restart', 'إعادة تشغيل')}
              </Button>
              <Button
                size="sm"
                variant="danger"
                onClick={() => setPendingAppOp({ name: r.name, op: 'app.stop' })}
                leadingIcon={<Square className="size-3.5" aria-hidden="true" />}
              >
                {bi(locale, 'Stop', 'إيقاف')}
              </Button>
            </>
          )}
          <Button
            size="sm"
            variant="danger"
            onClick={() => setPendingAppOp({ name: r.name, op: 'app.remove' })}
            leadingIcon={<Trash2 className="size-3.5" aria-hidden="true" />}
          >
            {bi(locale, 'Remove', 'إزالة')}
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
        subtitle={bi(
          locale,
          'Configure and supervise managed Go, Java, and Python application services per hosting account.',
          'تهيئة ومراقبة خدمات تطبيقات Go وJava وPython المدارة لكل حساب استضافة.',
        )}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state={capability} />}
        primaryAction={{
          label: bi(locale, 'New Project', 'مشروع جديد'),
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
            label: bi(locale, 'Refresh', 'تحديث'),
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
                    ariaLabel={bi(locale, 'Hosting Account', 'حساب الاستضافة')}
                    value={activeAccount.account}
                    onValueChange={setSelectedAccount}
                    options={(data.accounts ?? []).map(a => ({
                      value: a.account,
                      label: `${a.account} (${formatNumber((a.projects ?? []).length, locale)})`,
                      technical: true,
                    }))}
                  />
                }
                emptyTitle={bi(locale, 'No application projects configured', 'لا توجد مشاريع تطبيقات مهيأة')}
                emptyDescription={bi(
                  locale,
                  'Create a Go or Java application service for this account using New Project.',
                  'أنشئ خدمة تطبيق Go أو Java لهذا الحساب عبر زر مشروع جديد.',
                )}
              />

              {(activeAccount.environments ?? []).length > 0 && (
                <DataTable
                  rows={activeAccount.environments ?? []}
                  getRowId={e => `${e.name}-${e.version}`}
                  getRowLabel={e => e.name}
                  searchable={false}
                  columns={[
                    { id: 'name', header: bi(locale, 'Environment', 'البيئة'), mobileRole: 'primary', cell: e => <Tech>{e.name}</Tech> },
                    { id: 'ver', header: bi(locale, 'Version', 'الإصدار'), cell: e => <Tech>{e.version}</Tech> },
                    { id: 'state', header: bi(locale, 'State', 'الحالة'), cell: e => <ServiceStateBadge state={e.state} locale={locale} /> },
                  ]}
                />
              )}
            </>
          ) : (
            <EmptyState title={bi(locale, 'No accounts returned', 'لم يتم إرجاع حسابات')} />
          )}

          <Card>
            <CardHeader title={bi(locale, 'Host Application Toolchains', 'أدوات تشغيل التطبيقات على الخادم')} />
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
        title={bi(locale, 'Save Application Project', 'حفظ مشروع تطبيق')}
        footer={
          <div className="flex justify-end gap-2">
            <Button variant="ghost" onClick={() => setCreateOpen(false)}>{bi(locale, 'Cancel', 'إلغاء')}</Button>
            <Button
              variant="primary"
              loading={savingProj}
              disabled={!projName.trim() || !projRoot.trim() || !projStartup.trim()}
              onClick={() => void handleSaveProject()}
            >
              {bi(locale, 'Save Project', 'حفظ المشروع')}
            </Button>
          </div>
        }
      >
        <div className="space-y-4">
          <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
            <Field label={bi(locale, 'Project Name', 'اسم المشروع')} required>
              {({ id, describedBy }) => <Input id={id} aria-describedby={describedBy} technicalLtr value={projName} onChange={e => setProjName(e.target.value)} placeholder="api-service" />}
            </Field>
            <Field label={bi(locale, 'Runtime', 'بيئة التشغيل')} required>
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
              label={bi(locale, 'Application Root', 'المجلد الجذري للتطبيق')}
              value={projRoot}
              onChange={setProjRoot}
              account={activeAccount?.account ?? ''}
              placeholder="apps/api"
              required
            />
            <FolderPathField
              label={bi(locale, 'Startup Binary / JAR', 'ملف البدء')}
              value={projStartup}
              onChange={setProjStartup}
              expect="file"
              account={activeAccount?.account ?? ''}
              siteRoot={projRoot.trim()}
              placeholder="server"
              required
            />
            <Field label={bi(locale, 'Domain Binding', 'ربط النطاق')}>
              {({ id, describedBy }) => (
                <Select
                  id={id}
                  ariaDescribedBy={describedBy}
                  value={projDomainId}
                  onValueChange={setProjDomainId}
                  options={[
                    { value: '__none__', label: bi(locale, 'None (internal only)', 'بدون (داخلي فقط)') },
                    ...(activeAccount?.domains ?? []).map(d => ({ value: d.id, label: d.name })),
                  ]}
                />
              )}
            </Field>
            <Field label={bi(locale, 'Mount Path', 'مسار التوجيه')}>
              {({ id, describedBy }) => <Input id={id} aria-describedby={describedBy} technicalLtr value={projPath} onChange={e => setProjPath(e.target.value)} placeholder="/" />}
            </Field>
            <Field label={bi(locale, 'Port', 'المنفذ')}>
              {({ id, describedBy }) => <Input id={id} aria-describedby={describedBy} technicalLtr type="number" min={20000} max={29999} value={projPort} onChange={e => setProjPort(e.target.value)} />}
            </Field>
            {projRuntime === 'java' && (
              <Field label={bi(locale, 'JDK Version', 'إصدار JDK')}>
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
          <Field label={bi(locale, 'Custom Command Arguments (optional)', 'وسائط أمر مخصصة (اختياري)')}>
            {({ id, describedBy }) => <Input id={id} aria-describedby={describedBy} technicalLtr value={projCommand} onChange={e => setProjCommand(e.target.value)} />}
          </Field>
          <Field label={bi(locale, 'Environment Variables (KEY=VALUE per line)', 'متغيرات البيئة (KEY=VALUE لكل سطر)')}>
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
            label={bi(locale, 'Expose listener port beyond loopback', 'فتح منفذ الاستماع خارج العنوان المحلي')}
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
            ? bi(locale, 'Remove this application?', 'إزالة هذا التطبيق؟')
            : pendingAppOp?.op === 'app.stop'
              ? bi(locale, 'Stop this application?', 'إيقاف هذا التطبيق؟')
              : bi(locale, 'Restart this application?', 'إعادة تشغيل هذا التطبيق؟')
        }
        description={
          pendingAppOp?.op === 'app.remove'
            ? bi(locale, 'The application stops and its settings are deleted. Its files stay in the account.', 'يتوقف التطبيق وتُحذف إعداداته، وتبقى ملفاته في الحساب.')
            : pendingAppOp?.op === 'app.stop'
              ? bi(locale, 'Its visitors cannot reach it until you start it again.', 'لا يصل إليه الزوار حتى تشغّله من جديد.')
              : bi(locale, 'It is offline for a moment while it restarts.', 'يتوقف للحظات أثناء إعادة التشغيل.')
        }
        confirmLabel={
          pendingAppOp?.op === 'app.remove'
            ? bi(locale, 'Remove', 'إزالة')
            : pendingAppOp?.op === 'app.stop'
              ? bi(locale, 'Stop', 'إيقاف')
              : bi(locale, 'Restart', 'إعادة تشغيل')
        }
        targetLabel={pendingAppOp?.name ?? ''}
        destructive={pendingAppOp?.op === 'app.remove' || pendingAppOp?.op === 'app.stop'}
        onConfirm={async () => {
          if (!pendingAppOp || !activeAccount) return
          await runAppOp(
            { op: pendingAppOp.op, expectedRevision: activeAccount.revision, name: pendingAppOp.name },
            biTpl(locale, 'Executed {op} on {name}', 'تم تنفيذ {op} على {name}', {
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
        title={logDrawer ? logDrawer.name : bi(locale, 'Project Logs', 'سجلات المشروع')}
      >
        {logDrawer && (
          <div className="space-y-2">
            <div className="flex items-center gap-2 text-[13px] text-muted">
              <Terminal className="size-4" aria-hidden="true" />
              <span>{bi(locale, 'Service output', 'مخرجات الخدمة')}</span>
            </div>
            <pre dir="ltr" className="rounded-card border border-line bg-sunken p-3 text-[12px] leading-[18px] font-mono overflow-x-auto max-h-[420px]">
              {logDrawer.lines.length > 0 ? logDrawer.lines.join('\n') : bi(locale, 'No log lines returned.', 'لم يتم إرجاع أسطر سجل.')}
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
      pushToast({ tone: 'bad', title: bi(locale, 'Preview refused', 'تم رفض المعاينة'), description: parsed.message })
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
        message: biTpl(locale, 'Composer {action} queued for {domain}.', 'تمت جدولة أمر Composer {action} للنطاق {domain}.', {
          action: previewReview.action,
          domain: previewReview.domain,
        }),
      })
      pushToast({ tone: 'ok', title: bi(locale, 'Composer job queued', 'تمت جدولة مهمة Composer') })
      setPreviewReview(null)
      await load()
    } catch (err) {
      const parsed = parseApiFailure(err, locale)
      pushToast({ tone: 'bad', title: bi(locale, 'Apply refused', 'تم رفض التنفيذ'), description: parsed.message })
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
      pushToast({ tone: 'bad', title: bi(locale, 'Unable to read job log', 'تعذر قراءة سجل المهمة'), description: parsed.message })
    }
  }

  const packageColumns: readonly DataTableColumn<ComposerPackageRow>[] = [
    {
      id: 'name',
      header: bi(locale, 'Package', 'الحزمة'),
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
      header: bi(locale, 'Constraint', 'القيد'),
      cell: p => p.requirement ? <Tech>{p.requirement}</Tech> : '—',
    },
    {
      id: 'locked',
      header: bi(locale, 'Locked', 'المقفل'),
      cell: p => p.locked ? <Tech>{p.locked}</Tech> : '—',
    },
    {
      id: 'installed',
      header: bi(locale, 'Installed', 'المثبت'),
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
          label: bi(locale, 'Preview Update', 'معاينة التحديث'),
          onClick: () => void handlePreview('update'),
          disabled: !canPreview('update'),
        }}
        secondaryActions={[
          {
            id: 'preview-install',
            label: bi(locale, 'Preview Install', 'معاينة التثبيت'),
            disabled: !canPreview('install'),
            onSelect: () => void handlePreview('install'),
          },
          {
            id: 'refresh',
            label: bi(locale, 'Refresh', 'تحديث'),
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
            {bi(locale, 'Inspect Job Log', 'فحص سجل المهمة')}
          </Button>
        </div>
      )}

      {loading && !data ? (
        <TableSkeleton rows={6} />
      ) : !data ? null : (
        <div className="space-y-6">
          <Card>
            <CardHeader
              title={bi(locale, 'Target Site Document Root', 'جذر الموقع المستهدف')}
              subtitle={selectedProject ? <Bdi className="block font-mono">{`${selectedProject.account} · ${selectedProject.directory}`}</Bdi> : undefined}
            />
            <CardBody className="space-y-6">
              <FactGrid
                columns={4}
                items={[
                  {
                    id: 'bin',
                    label: bi(locale, 'Composer Binary', 'تنفيذي Composer'),
                    value: (
                      <div className="space-y-2">
                        <StatusBadge
                          tone={data.binary.state === 'read' ? 'ok' : 'bad'}
                          label={data.binary.state === 'read' ? bi(locale, 'Ready', 'جاهز') : bi(locale, 'Missing', 'مفقود')}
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
                    label: bi(locale, 'Composer Sites', 'مواقع Composer'),
                    value: formatNumber(data.projects.length, locale),
                  },
                  {
                    id: 'lock',
                    label: bi(locale, 'Manifest & Lock', 'الملف والقفل'),
                    value: data.selected ? (
                      <div className="space-y-2">
                        <StatusBadge
                          tone={data.selected.lockMatch ? 'ok' : 'warn'}
                          label={data.selected.lockMatch ? bi(locale, 'In sync', 'متطابق') : bi(locale, 'Drift', 'تفاوت')}
                        />
                        <div><Tech>{`${data.selected.manifest ? 'json' : '—'} / ${data.selected.lock ? 'lock' : '—'}`}</Tech></div>
                      </div>
                    ) : '—',
                  },
                  {
                    id: 'vendor',
                    label: bi(locale, 'Vendor Directory', 'مجلد vendor'),
                    value: data.selected
                      ? data.selected.vendor
                        ? bi(locale, 'Present', 'موجود')
                        : bi(locale, 'Absent', 'غير موجود')
                      : '—',
                  },
                ]}
              />
              <div className="grid grid-cols-1 lg:grid-cols-3 gap-4 items-start">
                <Field label={bi(locale, 'Site', 'الموقع')}>
                  {({ id, describedBy }) => (
                    <Select
                      id={id}
                      ariaDescribedBy={describedBy}
                      value={data.selected?.selector ?? selectedSelector}
                      onValueChange={setSelectedSelector}
                      placeholder={bi(locale, 'Select a site', 'اختر موقعاً')}
                      options={data.projects.map(p => ({
                        value: p.selector,
                        label: `${p.domain} (${p.account})`,
                        technical: true,
                      }))}
                    />
                  )}
                </Field>
                <Field label={bi(locale, 'PHP Version Override (optional)', 'تجاوز إصدار PHP (اختياري)')}>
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
                <Field label={bi(locale, 'Repository Mirror URL (optional)', 'رابط مرآة المستودع (اختياري)')}>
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
                searchPlaceholder={bi(locale, 'Filter Composer packages…', 'تصفية حزم Composer…')}
                searchMatcher={(p, q) => p.name.toLowerCase().includes(q)}
                emptyTitle={bi(locale, 'No packages listed', 'لا توجد حزم مدرجة')}
                emptyDescription={reasonLabel(locale, data.selected.reason)}
              />
            ) : (
              <EmptyState
                title={bi(locale, 'No Composer site selected', 'لم يتم تحديد موقع Composer')}
                description={
                  <IsolatedText
                    text={bi(
                      locale,
                      'Add a composer.json manifest inside a saved site document root to inspect packages.',
                      'أضف ملف composer.json داخل جذر موقع محفوظ لفحص الحزم.',
                    )}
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
        title={bi(locale, 'Review Composer Plan', 'مراجعة خطة Composer')}
        description={previewReview ? `${previewReview.action} · ${previewReview.domain}` : undefined}
        footer={
          <div className="flex justify-end gap-2">
            <Button variant="ghost" onClick={() => setPreviewReview(null)}>{bi(locale, 'Cancel', 'إلغاء')}</Button>
            <Button variant="primary" loading={applying} onClick={() => void handleApply()}>
              {bi(locale, 'Apply Job', 'تنفيذ المهمة')}
            </Button>
          </div>
        }
      >
        {previewReview && (
          <div className="space-y-4">
            <FactGrid
              columns={2}
              items={[
                { id: 'action', label: bi(locale, 'Action', 'الإجراء'), value: previewReview.action, technical: true },
                { id: 'php', label: bi(locale, 'PHP Version', 'إصدار PHP'), value: previewReview.phpVersion ?? '—', technical: true },
                { id: 'fp', label: bi(locale, 'Review Fingerprint', 'بصمة المراجعة'), value: previewReview.reviewFingerprint.slice(0, 16), technical: true },
                { id: 'graph', label: bi(locale, 'Graph Digest', 'ملخص الاعتماديات'), value: previewReview.graphDigest.slice(0, 16), technical: true },
              ]}
            />
            <DataTable
              rows={previewReview.packages}
              getRowId={p => p.name}
              getRowLabel={p => p.name}
              searchable={false}
              pageSize={10}
              columns={[
                { id: 'name', header: bi(locale, 'Package', 'الحزمة'), mobileRole: 'primary', cell: p => <Tech>{p.name}</Tech> },
                { id: 'version', header: bi(locale, 'Resolved Version', 'الإصدار المحدد'), cell: p => <Tech>{p.version}</Tech> },
                { id: 'dev', header: bi(locale, 'Group', 'المجموعة'), cell: p => p.development ? 'dev' : 'prod' },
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
        title={bi(locale, 'Composer Job Log', 'سجل مهمة Composer')}
      >
        <pre dir="ltr" className="rounded-card border border-line bg-sunken p-3 text-[12px] leading-[18px] font-mono overflow-x-auto max-h-[460px]">
          {jobLogText || bi(locale, 'No output recorded yet.', 'لم يتم تسجيل مخرجات بعد.')}
        </pre>
      </Drawer>
    </div>
  )
}
