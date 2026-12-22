import { Box, Play, Plus, RefreshCw, RotateCw, Square, Terminal, Trash2, Wrench } from 'lucide-react'
import { useMemo, useState } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Card, CardBody, CardHeader } from '../../../components/Card.tsx'
import { Columns } from '../../../components/Columns.tsx'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { DataTable, type DataTableColumn } from '../../../components/DataTable.tsx'
import { Dialog } from '../../../components/Dialog.tsx'
import { Drawer } from '../../../components/Drawer.tsx'
import { EmptyState } from '../../../components/EmptyState.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Field } from '../../../components/Field.tsx'
import { useForm, type FormHandle } from '../../../components/Form.tsx'
import { Input } from '../../../components/Input.tsx'
import { LiveFormNotice } from '../../../components/LiveFormNotice.tsx'
import { LiveReadState } from '../../../components/LiveReadState.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { Select } from '../../../components/Select.tsx'
import { TableSkeleton } from '../../../components/Skeleton.tsx'
import { StatStrip } from '../../../components/StatStrip.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { Tabs } from '../../../components/Tabs.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { apiGet, apiPost } from '../../../lib/api-client.ts'
import { containerEngineName, containerReasonLabel } from '../../../lib/container-reasons.ts'
import { isContainerName, isEnvText, isNetwork } from '../../../lib/form-rules.ts'
import { formatDateTime, formatNumber, toAsciiDigits } from '../../../lib/formatters.ts'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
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
import { stateLabel } from '../../../lib/state-labels.ts'
import { translate } from '../../../lib/i18n.tsx'
import './messages.ts'

/** The one section the server refuses a compose file without, in block or flow style. */
const COMPOSE_SERVICES = /(?:^|[{,]\s*)["']?services["']?\s*:/m

interface HostContainerRow {
  readonly id: string
  readonly name: string
  readonly image: string
  readonly state: string
  readonly status: string
  readonly ports: readonly string[]
}

interface HostEngineContainersEntry {
  readonly engine: 'podman' | 'docker'
  readonly state: 'read' | 'absent' | 'unavailable'
  readonly reason: string | null
  readonly version: string | null
  readonly revision: string | null
  readonly containers: readonly HostContainerRow[]
}

interface HostContainersResponse {
  readonly scope: 'host-engines'
  readonly state: 'read' | 'unavailable'
  readonly reason: string | null
  readonly observedAt: string
  readonly engines: readonly HostEngineContainersEntry[]
  readonly actions: { readonly lifecycle: boolean }
}

interface HostEngineFactEntry {
  readonly engine: 'podman' | 'docker'
  readonly state: 'read' | 'absent' | 'unavailable'
  readonly reason: string | null
  readonly version: string | null
  readonly facts: {
    readonly runtime: string | null
    readonly storageDriver: string | null
    readonly cgroupVersion: '1' | '2' | null
    readonly rootless: boolean | null
    readonly registries: readonly string[]
  } | null
  readonly images: readonly { readonly id: string; readonly tags: readonly string[]; readonly size: string | null }[]
  readonly networks: readonly { readonly id: string; readonly name: string; readonly driver: string }[]
  readonly volumes: readonly { readonly name: string; readonly driver: string }[]
}

interface HostContainerEngineResponse {
  readonly scope: 'host-engines'
  readonly state: 'read' | 'unavailable'
  readonly reason: string | null
  readonly observedAt: string
  readonly engines: readonly HostEngineFactEntry[]
}

interface CtrAccountRow {
  readonly username: string
  readonly available: boolean
  readonly reason: string | null
  readonly stacks: number
  readonly services: number
  readonly running: number
}

interface CtrAccountsResponse {
  readonly state: 'read' | 'unavailable'
  readonly reason: string | null
  readonly observedAt: string
  readonly version: string | null
  readonly accounts: readonly CtrAccountRow[]
}

interface CtrStatRow {
  readonly name: string
  readonly engine: 'podman' | 'docker'
  readonly state: string
  readonly cpu: string
  readonly memory: string
  readonly network: string
  readonly id: string
}

interface CtrStackService {
  readonly name: string
  readonly image: string
  readonly unit: string
  readonly state: string
  readonly ports: readonly string[]
  readonly restart: 'no' | 'on-failure' | 'always'
}

interface CtrStackRow {
  readonly name: string
  readonly app: string | null
  readonly enabled: boolean
  readonly yaml: string
  readonly envKeys: readonly string[]
  readonly notes: string
  readonly folder: string
  readonly networks: readonly string[]
  readonly updatedAt: string
  readonly services: readonly CtrStackService[]
}

interface CtrScopeResponse {
  readonly scope: 'host' | 'account'
  readonly account: string | null
  readonly state: 'read' | 'unavailable'
  readonly reason: string | null
  readonly observedAt: string
  readonly revision: string
  readonly version: string | null
  readonly stats: readonly CtrStatRow[]
  readonly images: readonly { readonly id: string; readonly tags: readonly string[]; readonly size: string | null }[]
  readonly networks: readonly { readonly name: string; readonly driver: string | null; readonly subnets: readonly string[] }[]
  readonly volumes: readonly { readonly name: string; readonly driver: string }[]
  readonly stacks: readonly CtrStackRow[]
  readonly logins: readonly { readonly host: string; readonly username: string }[]
  readonly actions: { readonly write: boolean; readonly jobs: boolean }
}

interface CtrDetailResponse {
  readonly scope: 'host' | 'account'
  readonly account: string | null
  readonly id: string
  readonly name: string
  readonly image: string
  readonly state: string
  readonly startedAt: string | null
  readonly exitCode: number | null
  readonly ips: readonly string[]
  readonly ports: readonly string[]
  readonly networks: readonly string[]
  readonly restart: string | null
  readonly mounts: readonly {
    readonly type: string
    readonly source: string
    readonly target: string
    readonly readOnly: boolean
  }[]
  readonly managed: {
    readonly stack: string
    readonly service: string
    readonly primary: boolean
    readonly restart: 'no' | 'on-failure' | 'always'
  } | null
  readonly logs: readonly string[]
}

interface CtrLogsResponse {
  readonly account: string
  readonly stack: string
  readonly lines: readonly string[]
}

interface CtrSearchResponse {
  readonly registry: string
  readonly results: readonly {
    readonly name: string
    readonly description: string
    readonly stars: number
    readonly official: boolean
  }[]
}

interface CtrRegistryRow {
  readonly host: string
  readonly namespace: string | null
  readonly mirror: string | null
}

interface CtrTemplateRow {
  readonly name: string
  readonly description: string
  readonly yaml: string
  readonly env: string
}

interface CtrAppRow {
  readonly id: string
  readonly name: string
  readonly description: string
  readonly version: string
  readonly port: number
}

interface CtrPolicyResponse {
  readonly revision: string
  readonly registries: readonly CtrRegistryRow[]
  readonly templates: readonly CtrTemplateRow[]
  readonly apps: readonly CtrAppRow[]
  readonly catalog: {
    readonly source: 'bundled' | 'signed'
    readonly sequence: number | null
    readonly expiresAt: string | null
    readonly reason: string | null
  }
  readonly feedUrl: string | null
  readonly configPath: string
  readonly stackPath: string
  readonly actions: { readonly save: boolean; readonly importCatalog: boolean }
}

interface JobResult {
  readonly job?: { readonly id: string; readonly kind: string }
}

type HostFlatRow = HostContainerRow & {
  readonly engine: 'podman' | 'docker'
  readonly revision: string | null
}

export function ContainersPage(props: WorkspacePageProps) {
  const { locale, t, pageTitle, breadcrumbs } = useWhmPageMeta(props)
  const { pushToast } = useToast()

  const [tab, setTab] = useState<'host' | 'accounts'>('host')
  const [chosenAccount, setSelectedAccount] = useState('')
  const [receipt, setReceipt] = useState<{ readonly id: string; readonly message: string } | null>(null)

  const [pendingHostOp, setPendingHostOp] = useState<{
    readonly row: HostFlatRow
    readonly action: 'stop' | 'restart'
  } | null>(null)

  const [startingHost, setStartingHost] = useState<string | null>(null)
  const [pendingStackOp, setPendingStackOp] = useState<{
    readonly name: string
    readonly op: 'stack.restart' | 'stack.update' | 'stack.remove'
  } | null>(null)

  const [dialogRevision, setDialogRevision] = useState('')
  const [stackEditorOpen, setStackEditorOpen] = useState(false)
  const [stackName, setStackName] = useState('')
  const [stackTemplate, setStackTemplate] = useState('__custom__')
  const [stackYaml, setStackYaml] = useState('')
  const [stackEnv, setStackEnv] = useState('')
  const [stackNotes, setStackNotes] = useState('')
  const [savingStack, setSavingStack] = useState(false)
  const stackForm = useForm()

  const [installAppOpen, setInstallAppOpen] = useState(false)
  const [installAppId, setInstallAppId] = useState('')
  const [installReleaseName, setInstallReleaseName] = useState('')
  const [installVersion, setInstallVersion] = useState('')
  const [installBind, setInstallBind] = useState<'127.0.0.1' | '0.0.0.0'>('127.0.0.1')
  const [installPort, setInstallPort] = useState('8080')
  const [installingApp, setInstallingApp] = useState(false)

  const [detailTarget, setDetailTarget] = useState<CtrDetailResponse | null>(null)
  const [detailLoading, setDetailLoading] = useState(false)
  const [stackLogsTarget, setStackLogsTarget] = useState<CtrLogsResponse | null>(null)

  const main = useLiveResource(
    async (signal) => {
      const [host, accs, pol] = await Promise.allSettled([
        apiGet<HostContainersResponse>('/api/server/software/containers', { signal }),
        apiGet<CtrAccountsResponse>('/api/server/software/containers/accounts', { signal }),
        apiGet<CtrPolicyResponse>('/api/server/software/containers/policy', { signal }),
      ])
      if (host.status === 'rejected') throw host.reason
      return {
        hostData: host.value,
        accountsData: accs.status === 'fulfilled' ? accs.value : null,
        policyData: pol.status === 'fulfilled' ? pol.value : null,
        partFailure: [accs, pol].find(r => r.status === 'rejected')?.reason as unknown,
      }
    },
    { topics: ['state', 'job', 'host:services'] },
  )
  const hostData = main.data?.hostData ?? null
  const accountsData = main.data?.accountsData ?? null
  const policyData = main.data?.policyData ?? null
  const loading = main.loading
  const loadAll = main.reload
  const selectedAccount =
    chosenAccount && accountsData?.accounts.some(a => a.username === chosenAccount)
      ? chosenAccount
      : (accountsData?.accounts[0]?.username ?? '')

  const scope = useLiveResource(
    (signal) =>
      selectedAccount
        ? apiGet<CtrScopeResponse>(
            `/api/server/software/containers/scope?account=${encodeURIComponent(selectedAccount)}`,
            { signal },
          )
        : Promise.resolve(null),
    { topics: ['state', 'job', 'host:services'], deps: [selectedAccount] },
  )
  const scopeData = scope.data
  const scopeLoading = scope.loading
  const loadError = main.error ?? scope.error
  const error = loadError ? parseApiFailure(loadError, locale) : null
  const partError = main.data?.partFailure ? parseApiFailure(main.data.partFailure, locale) : null

  const hostRows = useMemo<HostFlatRow[]>(() => {
    if (!hostData) return []
    const out: HostFlatRow[] = []
    for (const eng of hostData.engines) {
      for (const c of eng.containers) {
        out.push({ ...c, engine: eng.engine, revision: eng.revision })
      }
    }
    return out
  }, [hostData])

  const totalHostRunning = useMemo(
    () => hostRows.filter(r => r.state === 'running').length,
    [hostRows],
  )

  const runHostAction = async (row: HostFlatRow, action: 'start' | 'stop' | 'restart') => {
    if (!row.revision) {
      pushToast({
        tone: 'bad',
        title: translate(locale, 'xwhmSoftware.container.missingEngineRevision'),
        description: translate(locale, 'xwhmSoftware.container.refreshPageBeforeRunningContainer'),
      })
      return
    }
    const res = await apiPost<JobResult>('/api/server/software/containers/action', {
      engine: row.engine,
      containerId: row.id,
      action,
      expectedRevision: row.revision,
    })
    if (res.job?.id) {
      setReceipt({
        id: res.job.id,
        message: translate(locale, 'xwhmSoftware.container.containerActionSubmittedName', {
          action,
          name: row.name,
        }),
      })
    }
    pushToast({
      tone: 'ok',
      title: translate(locale, 'xwhmSoftware.container.containerActionQueued'),
    })
    await loadAll()
  }

  const startHostContainer = async (row: HostFlatRow) => {
    setStartingHost(row.id)
    try {
      await runHostAction(row, 'start')
    } catch (err) {
      const parsed = parseApiFailure(err, locale)
      pushToast({ tone: 'bad', title: translate(locale, 'xwhmSoftware.container.operationRefused'), description: parsed.message })
    } finally {
      setStartingHost(null)
    }
  }

  // Dialogs pass the revision they opened with, so a concurrent change is refused instead of overwritten.
  // Answers whether the change was accepted: a dialog closes only then, so a refused one keeps what was typed.
  const runAccountOp = async (action: Record<string, unknown>, okTitle: string, revision?: string, form?: FormHandle): Promise<boolean> => {
    if (!scopeData || !selectedAccount) return false
    try {
      const res = await apiPost<JobResult>('/api/server/software/containers/op', {
        account: selectedAccount,
        expectedRevision: revision ?? scopeData.revision,
        action,
      })
      if (res.job?.id) {
        setReceipt({ id: res.job.id, message: okTitle })
      }
      pushToast({ tone: 'ok', title: okTitle })
      await scope.reload()
      return true
    } catch (err) {
      if (form?.refuse(err)) return false
      const parsed = parseApiFailure(err, locale)
      pushToast({ tone: 'bad', title: translate(locale, 'xwhmSoftware.container.operationRefused'), description: parsed.message })
      return false
    }
  }

  const handleConfirmStackOp = async () => {
    if (!pendingStackOp) return
    await runAccountOp(
      { op: pendingStackOp.op, name: pendingStackOp.name },
      translate(locale, 'xwhmSoftware.container.stackNameOp', {
        name: pendingStackOp.name,
        op: pendingStackOp.op,
      }),
    )
    setPendingStackOp(null)
  }

  const openEditStack = (stack?: CtrStackRow) => {
    setDialogRevision(scopeData?.revision ?? '')
    if (stack) {
      setStackName(stack.name)
      setStackTemplate('__custom__')
      setStackYaml(stack.yaml)
      setStackEnv('')
      setStackNotes(stack.notes)
    } else {
      setStackName('')
      setStackTemplate('__custom__')
      setStackYaml('services:\n  app:\n    image: docker.io/library/nginx:alpine\n    ports:\n      - "127.0.0.1:8080:80"\n')
      setStackEnv('')
      setStackNotes('')
    }
    setStackEditorOpen(true)
  }

  const applyTemplate = (tplName: string) => {
    setStackTemplate(tplName)
    if (tplName === '__custom__') return
    const tpl = policyData?.templates.find(t => t.name === tplName)
    if (tpl) {
      setStackYaml(tpl.yaml)
      setStackEnv(tpl.env)
      if (!stackName) setStackName(tpl.name)
    }
  }

  const handleSaveStack = async () => {
    if (!scopeData || !selectedAccount) return
    setSavingStack(true)
    try {
      const saved = await runAccountOp(
        {
          op: 'stack.save',
          name: stackName.trim(),
          yaml: stackYaml,
          env: stackEnv.trim() ? stackEnv : null,
          notes: stackNotes.trim(),
          template: stackTemplate === '__custom__' ? null : stackTemplate,
        },
        translate(locale, 'xwhmSoftware.container.stackNameSaved', { name: stackName.trim() }),
        dialogRevision,
        stackForm,
      )
      if (saved) setStackEditorOpen(false)
    } finally {
      setSavingStack(false)
    }
  }

  const openInstallApp = () => {
    const first = policyData?.apps[0]
    setDialogRevision(scopeData?.revision ?? '')
    setInstallAppId(first?.id ?? '')
    setInstallReleaseName(first?.id ?? '')
    setInstallVersion(first?.version ?? '')
    setInstallBind('127.0.0.1')
    setInstallPort(String(first?.port ?? 8080))
    setInstallAppOpen(true)
  }

  const handleInstallApp = async () => {
    if (!scopeData || !selectedAccount || !installAppId) return
    setInstallingApp(true)
    try {
      const installed = await runAccountOp(
        {
          op: 'app.install',
          app: installAppId,
          name: installReleaseName.trim(),
          version: installVersion.trim(),
          bind: installBind,
          port: Number(installPort),
          memoryMb: null,
          cpuPercent: null,
        },
        translate(locale, 'xwhmSoftware.container.applicationNameInstalled', { name: installReleaseName.trim() }),
        dialogRevision,
      )
      if (installed) setInstallAppOpen(false)
    } finally {
      setInstallingApp(false)
    }
  }

  const openContainerDetail = async (row: CtrStatRow) => {
    if (!selectedAccount) return
    setDetailLoading(true)
    try {
      const detail = await apiGet<CtrDetailResponse>(
        `/api/server/software/containers/detail?account=${encodeURIComponent(selectedAccount)}&engine=${encodeURIComponent(row.engine)}&id=${encodeURIComponent(row.id)}`,
      )
      setDetailTarget(detail)
    } catch (err) {
      const parsed = parseApiFailure(err, locale)
      pushToast({ tone: 'bad', title: translate(locale, 'xwhmSoftware.container.unableReadContainer'), description: parsed.message })
    } finally {
      setDetailLoading(false)
    }
  }

  const openStackLogs = async (stackNameTarget: string) => {
    if (!selectedAccount) return
    try {
      const logs = await apiGet<CtrLogsResponse>(
        `/api/server/software/containers/stack-logs?account=${encodeURIComponent(selectedAccount)}&stack=${encodeURIComponent(stackNameTarget)}`,
      )
      setStackLogsTarget(logs)
    } catch (err) {
      const parsed = parseApiFailure(err, locale)
      pushToast({ tone: 'bad', title: translate(locale, 'xwhmSoftware.container.unableLoadStackLogs'), description: parsed.message })
    }
  }

  const hostColumns: readonly DataTableColumn<HostFlatRow>[] = [
    {
      id: 'name',
      header: translate(locale, 'xwhmSoftware.container.container'),
      mobileRole: 'primary',
      sortValue: r => r.name,
      cell: r => (
        <div className="min-w-0">
          <div className="font-medium text-text"><Tech>{r.name}</Tech></div>
          <div className="text-[12px] text-muted"><Tech>{r.id.slice(0, 12)}</Tech></div>
        </div>
      ),
    },
    {
      id: 'engine',
      header: translate(locale, 'xwhmSoftware.common.engine'),
      mobileRole: 'secondary',
      sortValue: r => r.engine,
      cell: r => <StatusBadge tone="info" label={r.engine} />,
    },
    {
      id: 'image',
      header: translate(locale, 'xwhmSoftware.container.image'),
      sortValue: r => r.image,
      // An image without a tag is named by its digest, which has no place to break.
      cell: r => <Bdi className="font-mono wrap-anywhere">{r.image}</Bdi>,
    },
    {
      id: 'state',
      header: translate(locale, 'xwhmSoftware.common.state'),
      mobileRole: 'metric',
      sortValue: r => r.state,
      cell: r => (
        <div className="flex flex-wrap items-center gap-2">
          <ServiceStateBadge state={r.state} locale={locale} />
          <span className="text-[12px] text-muted"><Bdi>{toAsciiDigits(r.status)}</Bdi></span>
        </div>
      ),
    },
    {
      id: 'ports',
      header: translate(locale, 'xwhmSoftware.container.ports'),
      cell: r => (r.ports.length > 0 ? <Tech>{r.ports.join(', ')}</Tech> : <span className="text-muted">—</span>),
    },
    {
      id: 'actions',
      header: translate(locale, 'common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: r => (
        <div className="flex flex-wrap justify-end gap-1">
          {r.state !== 'running' && (
            <Button
              size="sm"
              variant="secondary"
              loading={startingHost === r.id}
              disabled={!hostData?.actions.lifecycle || !r.revision || startingHost !== null}
              onClick={() => void startHostContainer(r)}
              leadingIcon={<Play className="size-3.5" aria-hidden="true" />}
            >
              {translate(locale, 'xwhmSoftware.common.start')}
            </Button>
          )}
          {r.state === 'running' && (
            <>
              <Button
                size="sm"
                variant="secondary"
                disabled={!hostData?.actions.lifecycle || !r.revision}
                onClick={() => setPendingHostOp({ row: r, action: 'restart' })}
                leadingIcon={<RotateCw className="size-3.5" aria-hidden="true" />}
              >
                {translate(locale, 'xwhmSoftware.common.restart')}
              </Button>
              <Button
                size="sm"
                variant="danger"
                disabled={!hostData?.actions.lifecycle || !r.revision}
                onClick={() => setPendingHostOp({ row: r, action: 'stop' })}
                leadingIcon={<Square className="size-3.5" aria-hidden="true" />}
              >
                {translate(locale, 'xwhmSoftware.common.stop')}
              </Button>
            </>
          )}
        </div>
      ),
    },
  ]

  const stackColumns: readonly DataTableColumn<CtrStackRow>[] = [
    {
      id: 'name',
      header: translate(locale, 'xwhmSoftware.container.stack'),
      mobileRole: 'primary',
      sortValue: s => s.name,
      cell: s => (
        <div className="min-w-0">
          <div className="font-medium text-text"><Tech>{s.name}</Tech></div>
          {s.app && <div className="text-[12px] text-muted">{s.app}</div>}
        </div>
      ),
    },
    {
      id: 'services',
      header: translate(locale, 'xwhmSoftware.container.services'),
      mobileRole: 'secondary',
      cell: s => (
        <div className="flex flex-wrap gap-1.5">
          {s.services.map(svc => (
            <span key={svc.name} className="inline-flex items-center gap-1 rounded-pill border border-line bg-subtle px-2 py-0.5 text-[12px]">
              <Tech>{svc.name}</Tech>
              <ServiceStateBadge state={svc.state} locale={locale} />
            </span>
          ))}
        </div>
      ),
    },
    {
      id: 'updated',
      header: translate(locale, 'xwhmSoftware.container.updated'),
      cell: s => <TimestampCell value={s.updatedAt} locale={locale} />,
    },
    {
      id: 'actions',
      header: translate(locale, 'common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: s => (
        <div className="flex flex-wrap justify-end gap-1">
          <Button size="sm" variant="ghost" onClick={() => openStackLogs(s.name)}>
            {translate(locale, 'xwhmSoftware.common.logs')}
          </Button>
          <Button size="sm" variant="ghost" disabled={!scopeData?.actions.write} onClick={() => openEditStack(s)}>
            {translate(locale, 'common.edit')}
          </Button>
          <Button
            size="sm"
            variant="secondary"
            disabled={!scopeData?.actions.write}
            onClick={() => setPendingStackOp({ name: s.name, op: 'stack.restart' })}
          >
            {translate(locale, 'xwhmSoftware.common.restart')}
          </Button>
          <Button
            size="sm"
            variant="secondary"
            disabled={!scopeData?.actions.jobs}
            onClick={() => setPendingStackOp({ name: s.name, op: 'stack.update' })}
          >
            {translate(locale, 'xwhmSoftware.container.update')}
          </Button>
          <Button
            size="sm"
            variant="danger"
            disabled={!scopeData?.actions.write}
            onClick={() => setPendingStackOp({ name: s.name, op: 'stack.remove' })}
          >
            {translate(locale, 'xwhmSoftware.common.remove')}
          </Button>
        </div>
      ),
    },
  ]

  const statColumns: readonly DataTableColumn<CtrStatRow>[] = [
    {
      id: 'name',
      header: translate(locale, 'xwhmSoftware.container.container'),
      mobileRole: 'primary',
      sortValue: r => r.name,
      cell: r => (
        <button
          type="button"
          className="text-start font-medium text-accent hover:underline cursor-pointer"
          onClick={() => void openContainerDetail(r)}
        >
          <Tech>{r.name}</Tech>
        </button>
      ),
    },
    {
      id: 'state',
      header: translate(locale, 'xwhmSoftware.common.state'),
      cell: r => <ServiceStateBadge state={r.state} locale={locale} />,
    },
    {
      id: 'cpu',
      header: translate(locale, 'xwhmSoftware.container.cpu'),
      align: 'end',
      numeric: true,
      cell: r => <Tech>{r.cpu}</Tech>,
    },
    {
      id: 'memory',
      header: translate(locale, 'xwhmSoftware.container.memory'),
      align: 'end',
      numeric: true,
      cell: r => <Tech>{r.memory}</Tech>,
    },
    {
      id: 'network',
      header: translate(locale, 'xwhmSoftware.container.networkIO'),
      align: 'end',
      numeric: true,
      cell: r => <Tech>{r.network}</Tech>,
    },
  ]

  const capability = hostData?.state === 'read' && !partError ? 'verified' : 'unavailable'

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={
          <LiveReadState
            state={capability}
            detail={containerReasonLabel(locale, hostData?.reason)}
          />
        }
        primaryAction={{
          label: translate(locale, 'common.refresh'),
          icon: <RefreshCw className="size-4" aria-hidden="true" />,
          onClick: () => void loadAll(),
        }}
      />

      <ApiErrorBanner error={error} onRetry={() => void loadAll()} locale={locale} />
      {partError && (
        <ErrorState
          tone="warn"
          title={t('states.partialDataTitle')}
          message={partError.message}
          unknownOutcome={partError.unknownOutcome}
          onRetry={() => void loadAll()}
        />
      )}
      {receipt && <JobReceiptBanner jobId={receipt.id} message={receipt.message} locale={locale} />}

      {loading && !hostData ? (
        <TableSkeleton rows={6} />
      ) : (
        <Tabs
          value={tab}
          onValueChange={v => setTab(v === 'accounts' ? 'accounts' : 'host')}
          items={[
            {
              value: 'host',
              label: translate(locale, 'xwhmSoftware.container.hostContainers'),
              content: (
                <div className="space-y-6">
                  <DataTable
                    rows={hostRows}
                    columns={hostColumns}
                    getRowId={r => `${r.engine}:${r.id}`}
                    getRowLabel={r => r.name}
                    searchPlaceholder={translate(locale, 'xwhmSoftware.container.filterContainersImages')}
                    searchMatcher={(r, q) =>
                      r.name.toLowerCase().includes(q) ||
                      r.image.toLowerCase().includes(q) ||
                      r.engine.toLowerCase().includes(q)
                    }
                    emptyTitle={translate(locale, 'xwhmSoftware.container.noHostContainersFound')}
                    emptyDescription={translate(locale, 'xwhmSoftware.container.hostPodmanDockerEnginesReported')}
                  />
                  {hostData && (
                    <StatStrip
                      items={[
                        {
                          id: 'engines',
                          label: translate(locale, 'xwhmSoftware.container.enginesDetected'),
                          value: formatNumber(hostData.engines.filter(e => e.state === 'read').length, locale),
                          helper: hostData.engines.map(e => `${e.engine}: ${e.version ?? stateLabel(locale, e.state)}`).join(' · '),
                        },
                        {
                          id: 'total',
                          label: translate(locale, 'xwhmSoftware.container.containers'),
                          value: formatNumber(hostRows.length, locale),
                        },
                        {
                          id: 'running',
                          label: translate(locale, 'xwhmSoftware.container.running'),
                          value: formatNumber(totalHostRunning, locale),
                          badge: { tone: totalHostRunning > 0 ? 'ok' : 'neutral', label: translate(locale, 'common.active') },
                        },
                        {
                          id: 'observed',
                          label: translate(locale, 'xwhmSoftware.container.lastObserved'),
                          value: <Bdi data-ds-ts="true">{formatDateTime(hostData.observedAt, locale)}</Bdi>,
                        },
                      ]}
                    />
                  )}
                </div>
              ),
            },
            {
              value: 'accounts',
              label: translate(locale, 'xwhmSoftware.container.accountStacksWorkspaces'),
              content: (
                <div className="space-y-6">
                  {scopeLoading ? (
                    <TableSkeleton rows={4} />
                  ) : (
                    <>
                      {scopeData && !scopeData.actions.write && (
                        <p role="note" className="text-sm text-muted">
                          {translate(locale, 'xwhmSoftware.container.serverReadsContainersButCannot')}
                        </p>
                      )}
                      <DataTable
                        rows={scopeData?.stacks ?? []}
                        columns={stackColumns}
                        getRowId={s => s.name}
                        getRowLabel={s => s.name}
                        searchPlaceholder={translate(locale, 'xwhmSoftware.container.filterStacks')}
                        searchMatcher={(s, q) => s.name.toLowerCase().includes(q) || (s.app ?? '').toLowerCase().includes(q)}
                        toolbarExtra={
                          <>
                            <div className="w-56">
                              <Select
                                ariaLabel={translate(locale, 'xwhmSoftware.common.account')}
                                value={selectedAccount}
                                onValueChange={setSelectedAccount}
                                placeholder={translate(locale, 'xwhmSoftware.common.selectAccount')}
                                options={(accountsData?.accounts ?? []).map(acc => ({
                                  value: acc.username,
                                  label: `${acc.username} (${formatNumber(acc.stacks, locale)} / ${formatNumber(acc.running, locale)})`,
                                }))}
                              />
                            </div>
                            {accountsData?.version && (
                              <span className="text-[12px] leading-[18px] text-muted">
                                {translate(locale, 'xwhmSoftware.container.runtimeVersionVer', { ver: accountsData.version })}
                              </span>
                            )}
                            {policyData && policyData.apps.length > 0 && (
                              <Button
                                size="sm"
                                variant="secondary"
                                disabled={!scopeData?.actions.write}
                                onClick={openInstallApp}
                                leadingIcon={<Box className="size-4" aria-hidden="true" />}
                              >
                                {translate(locale, 'xwhmSoftware.container.installCatalogApp')}
                              </Button>
                            )}
                            <Button
                              size="sm"
                              variant="primary"
                              disabled={!scopeData?.actions.write}
                              onClick={() => openEditStack()}
                              leadingIcon={<Plus className="size-4" aria-hidden="true" />}
                            >
                              {translate(locale, 'xwhmSoftware.container.newStack')}
                            </Button>
                          </>
                        }
                        emptyTitle={translate(locale, 'xwhmSoftware.container.noComposeStacksAccount')}
                      />

                      {scopeData && (
                        <DataTable
                          rows={scopeData.stats}
                          columns={statColumns}
                          getRowId={r => r.id}
                          getRowLabel={r => r.name}
                          searchPlaceholder={translate(locale, 'xwhmSoftware.container.filterRunningStats')}
                          searchMatcher={(r, q) => r.name.toLowerCase().includes(q)}
                          emptyTitle={translate(locale, 'xwhmSoftware.container.noActiveRootlessContainers')}
                        />
                      )}
                    </>
                  )}
                </div>
              ),
            },
          ]}
        />
      )}

      <ConfirmDialog
        reversible
        open={Boolean(pendingHostOp)}
        onOpenChange={open => {
          if (!open) setPendingHostOp(null)
        }}
        title={
          pendingHostOp?.action === 'stop'
            ? translate(locale, 'xwhmSoftware.container.stopContainer')
            : translate(locale, 'xwhmSoftware.container.restartContainer')
        }
        description={
          pendingHostOp?.action === 'stop'
            ? translate(locale, 'xwhmSoftware.container.whatServesGoesOfflineUntil')
            : translate(locale, 'xwhmSoftware.container.whatServesOfflineMomentWhile')
        }
        confirmLabel={pendingHostOp?.action === 'stop' ? translate(locale, 'xwhmSoftware.common.stop') : translate(locale, 'xwhmSoftware.common.restart')}
        targetLabel={pendingHostOp?.row.name ?? ''}
        destructive={pendingHostOp?.action === 'stop'}
        onConfirm={async () => {
          if (pendingHostOp) await runHostAction(pendingHostOp.row, pendingHostOp.action)
        }}
      />

      <ConfirmDialog
        reversible={false}
        open={Boolean(pendingStackOp)}
        onOpenChange={open => {
          if (!open) setPendingStackOp(null)
        }}
        title={
          pendingStackOp?.op === 'stack.remove'
            ? translate(locale, 'xwhmSoftware.container.removeStack')
            : pendingStackOp?.op === 'stack.update'
              ? translate(locale, 'xwhmSoftware.container.updateStack')
              : translate(locale, 'xwhmSoftware.container.restartStack')
        }
        description={
          pendingStackOp?.op === 'stack.remove'
            ? translate(locale, 'xwhmSoftware.container.containersStopDefinitionDeletedCannot')
            : pendingStackOp?.op === 'stack.update'
              ? translate(locale, 'xwhmSoftware.container.newestImagesDownloadedStackRestarts')
              : translate(locale, 'xwhmSoftware.container.whatServesOfflineMomentWhileRestarts')
        }
        confirmLabel={
          pendingStackOp?.op === 'stack.remove'
            ? translate(locale, 'xwhmSoftware.common.remove')
            : pendingStackOp?.op === 'stack.update'
              ? translate(locale, 'xwhmSoftware.container.update')
              : translate(locale, 'xwhmSoftware.common.restart')
        }
        targetLabel={pendingStackOp?.name ?? ''}
        destructive={pendingStackOp?.op === 'stack.remove'}
        onConfirm={handleConfirmStackOp}
      />

      <Dialog
        open={stackEditorOpen}
        form={stackForm}
        onOpenChange={setStackEditorOpen}
        title={translate(locale, 'xwhmSoftware.container.saveComposeStack')}
        description={translate(locale, 'xwhmSoftware.container.defineComposeYamlOptionalEnvironment')}
        footer={
          <div className="flex justify-end gap-2">
            <Button variant="ghost" onClick={() => setStackEditorOpen(false)}>
              {translate(locale, 'common.cancel')}
            </Button>
            <Button
              variant="primary"
              loading={savingStack}
              disabled={!scopeData?.actions.write}
              onClick={() => void handleSaveStack()}
            >
              {translate(locale, 'xwhmSoftware.container.saveStack')}
            </Button>
          </div>
        }
      >
        <div className="space-y-4">
          <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
            <Field
              label={translate(locale, 'xwhmSoftware.container.stackName')}
              name="name"
              required
              problem={isContainerName(stackName.trim()) ? null : translate(locale, 'xwhmSoftware.container.nameRule')}
            >
              {({ id, describedBy, invalid }) => (
                <Input
                  id={id}
                  aria-describedby={describedBy}
                  aria-invalid={invalid || undefined}
                  technicalLtr
                  value={stackName}
                  onChange={e => setStackName(e.target.value)}
                  placeholder="web-app"
                />
              )}
            </Field>
            <Field label={translate(locale, 'xwhmSoftware.container.template')}>
              {({ id, describedBy, invalid }) => (
                <Select
                  id={id}
                  ariaDescribedBy={describedBy}
                  invalid={invalid}
                  value={stackTemplate}
                  onValueChange={applyTemplate}
                  options={[
                    { value: '__custom__', label: translate(locale, 'xwhmSoftware.container.customYaml') },
                    ...(policyData?.templates ?? []).map(t => ({ value: t.name, label: `${t.name} — ${t.description}` })),
                  ]}
                />
              )}
            </Field>
          </div>
          <Field
            label={translate(locale, 'xwhmSoftware.container.composeYaml')}
            name="yaml"
            required
            problem={COMPOSE_SERVICES.test(stackYaml) ? null : translate(locale, 'xwhmSoftware.container.composeNeedsServices')}
          >
            {({ id, describedBy }) => (
              <textarea
                id={id}
                aria-describedby={describedBy}
                dir="ltr"
                rows={8}
                className="ds-input font-mono text-[13px] min-h-[160px] py-2"
                value={stackYaml}
                onChange={e => setStackYaml(e.target.value)}
              />
            )}
          </Field>
          <Field
            label={translate(locale, 'xwhmSoftware.container.environmentEnv')}
            name="env"
            problem={isEnvText(stackEnv) ? null : translate(locale, 'xwhmSoftware.container.envLineRule')}
          >
            {({ id, describedBy }) => (
              <textarea
                id={id}
                aria-describedby={describedBy}
                dir="ltr"
                rows={3}
                className="ds-input font-mono text-[13px] min-h-[80px] py-2"
                value={stackEnv}
                onChange={e => setStackEnv(e.target.value)}
              />
            )}
          </Field>
          <Field label={translate(locale, 'xwhmSoftware.container.notes')}>
            {({ id, describedBy }) => (
              <Input
                id={id}
                aria-describedby={describedBy}
                value={stackNotes}
                onChange={e => setStackNotes(e.target.value)}
              />
            )}
          </Field>
        </div>
      </Dialog>

      <Dialog
        open={installAppOpen}
        onOpenChange={setInstallAppOpen}
        title={translate(locale, 'xwhmSoftware.container.installCatalogApplication')}
        footer={
          <div className="flex justify-end gap-2">
            <Button variant="ghost" onClick={() => setInstallAppOpen(false)}>
              {translate(locale, 'common.cancel')}
            </Button>
            <Button
              variant="primary"
              loading={installingApp}
              disabled={!scopeData?.actions.write}
              onClick={() => void handleInstallApp()}
            >
              {translate(locale, 'xwhmSoftware.common.install')}
            </Button>
          </div>
        }
      >
        <div className="space-y-4">
          <Field label={translate(locale, 'xwhmSoftware.container.catalogApp')} required>
            {({ id, describedBy, invalid }) => (
              <Select
                id={id}
                ariaDescribedBy={describedBy}
                invalid={invalid}
                value={installAppId}
                onValueChange={val => {
                  setInstallAppId(val)
                  const app = policyData?.apps.find(a => a.id === val)
                  if (app) {
                    setInstallReleaseName(app.id)
                    setInstallVersion(app.version)
                    setInstallPort(String(app.port))
                  }
                }}
                options={(policyData?.apps ?? []).map(a => ({
                  value: a.id,
                  label: `${a.name} (${a.version})`,
                }))}
              />
            )}
          </Field>
          <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
            <Field
              label={translate(locale, 'xwhmSoftware.container.stackName')}
              required
              problem={isContainerName(installReleaseName.trim()) ? null : translate(locale, 'xwhmSoftware.container.nameRule')}
            >
              {({ id, describedBy }) => (
                <Input
                  id={id}
                  aria-describedby={describedBy}
                  technicalLtr
                  value={installReleaseName}
                  onChange={e => setInstallReleaseName(e.target.value)}
                />
              )}
            </Field>
            <Field label={translate(locale, 'xwhmSoftware.container.versionTag')} required>
              {({ id, describedBy }) => (
                <Input
                  id={id}
                  aria-describedby={describedBy}
                  technicalLtr
                  value={installVersion}
                  onChange={e => setInstallVersion(e.target.value)}
                />
              )}
            </Field>
            <Field label={translate(locale, 'xwhmSoftware.container.bindAddress')}>
              {({ id, describedBy }) => (
                <Select
                  id={id}
                  ariaDescribedBy={describedBy}
                  value={installBind}
                  onValueChange={v => setInstallBind(v === '0.0.0.0' ? '0.0.0.0' : '127.0.0.1')}
                  options={[
                    { value: '127.0.0.1', label: translate(locale, 'xwhmSoftware.container.127001Loopback') },
                    { value: '0.0.0.0', label: translate(locale, 'xwhmSoftware.container.0000Public') },
                  ]}
                />
              )}
            </Field>
            <Field label={translate(locale, 'xwhmSoftware.container.hostPort')} required>
              {({ id, describedBy }) => (
                <Input
                  id={id}
                  aria-describedby={describedBy}
                  technicalLtr
                  type="number"
                  min={1024}
                  max={65535}
                  value={installPort}
                  onChange={e => setInstallPort(e.target.value)}
                />
              )}
            </Field>
          </div>
        </div>
      </Dialog>

      <Drawer
        open={Boolean(detailTarget) || detailLoading}
        onOpenChange={open => {
          if (!open) setDetailTarget(null)
        }}
        title={detailTarget ? detailTarget.name : translate(locale, 'xwhmSoftware.container.containerDetails')}
        description={detailTarget?.image}
      >
        {detailTarget && (
          <div className="space-y-6">
            <FactGrid
              columns={2}
              items={[
                { id: 'state', label: translate(locale, 'xwhmSoftware.common.state'), value: <ServiceStateBadge state={detailTarget.state} locale={locale} /> },
                { id: 'id', label: translate(locale, 'xwhmSoftware.common.id'), value: detailTarget.id.slice(0, 16), technical: true },
                { id: 'ips', label: translate(locale, 'xwhmSoftware.container.ips'), value: detailTarget.ips.join(', ') || '—', technical: true },
                { id: 'ports', label: translate(locale, 'xwhmSoftware.container.ports'), value: detailTarget.ports.join(', ') || '—', technical: true },
                { id: 'restart', label: translate(locale, 'xwhmSoftware.container.restartPolicy'), value: detailTarget.restart ?? '—', technical: true },
                { id: 'started', label: translate(locale, 'xwhmSoftware.container.started'), value: <TimestampCell value={detailTarget.startedAt} locale={locale} /> },
              ]}
            />
            {detailTarget.mounts.length > 0 && (
              <div className="space-y-2">
                <h3 className="text-[15px] font-semibold text-text">{translate(locale, 'xwhmSoftware.container.mounts')}</h3>
                <ul className="ps-4 space-y-1 text-[13px] text-text-2">
                  {detailTarget.mounts.map((m, i) => (
                    <li key={`${m.target}-${i}`}>
                      <Tech>{`${m.source} -> ${m.target}`}</Tech> ({m.readOnly ? 'ro' : 'rw'})
                    </li>
                  ))}
                </ul>
              </div>
            )}
            <div className="space-y-2">
              <h3 className="text-[15px] font-semibold text-text flex items-center gap-2">
                <Terminal className="size-4" aria-hidden="true" />
                <span>{translate(locale, 'xwhmSoftware.container.recentLogs')}</span>
              </h3>
              <pre dir="ltr" className="rounded-card border border-line bg-sunken p-3 text-[12px] leading-[18px] font-mono overflow-x-auto max-h-[260px]">
                {detailTarget.logs.length > 0 ? detailTarget.logs.join('\n') : translate(locale, 'xwhmSoftware.common.noLogLinesReturned')}
              </pre>
            </div>
          </div>
        )}
      </Drawer>

      <Drawer
        open={Boolean(stackLogsTarget)}
        onOpenChange={open => {
          if (!open) setStackLogsTarget(null)
        }}
        title={stackLogsTarget ? `${stackLogsTarget.stack}` : translate(locale, 'xwhmSoftware.container.stackLogs')}
        description={stackLogsTarget?.account}
      >
        {stackLogsTarget && (
          <pre dir="ltr" className="rounded-card border border-line bg-sunken p-3 text-[12px] leading-[18px] font-mono overflow-x-auto max-h-[420px]">
            {stackLogsTarget.lines.length > 0 ? stackLogsTarget.lines.join('\n') : translate(locale, 'xwhmSoftware.common.noLogLinesReturned')}
          </pre>
        )}
      </Drawer>
    </div>
  )
}

export function ContainerEnginePage(props: WorkspacePageProps) {
  const { locale, t, pageTitle, breadcrumbs } = useWhmPageMeta(props)
  const { pushToast } = useToast()

  const [tab, setTab] = useState<'runtime' | 'images' | 'storage' | 'policy'>('runtime')
  const [chosenAccount, setSelectedAccount] = useState('')
  const [receipt, setReceipt] = useState<{ readonly id: string; readonly message: string } | null>(null)

  const [dialogRevision, setDialogRevision] = useState('')
  const openDialog = (setOpen: (open: boolean) => void) => {
    setDialogRevision(scopeData?.revision ?? '')
    setOpen(true)
  }
  const [pullOpen, setPullOpen] = useState(false)
  const [pullImageRef, setPullImageRef] = useState('')
  const [chosenRegistry, setSearchRegistry] = useState('')
  const [searchTerm, setSearchTerm] = useState('')
  const [searchResults, setSearchResults] = useState<CtrSearchResponse | null>(null)
  const [searching, setSearching] = useState(false)

  const [loginOpen, setLoginOpen] = useState(false)
  const [loginHost, setLoginHost] = useState('')
  const [loginUser, setLoginUser] = useState('')
  const [loginPassword, setLoginPassword] = useState('')

  const [networkOpen, setNetworkOpen] = useState(false)
  const [networkName, setNetworkName] = useState('')
  const [networkSubnet, setNetworkSubnet] = useState('')

  const [volumeOpen, setVolumeOpen] = useState(false)
  const [volumeName, setVolumeName] = useState('')

  const [savingPolicy, setSavingPolicy] = useState(false)
  const [catalogEnvelopeOpen, setCatalogEnvelopeOpen] = useState(false)
  const [catalogUrlInput, setCatalogUrlInput] = useState('')
  const [catalogEnvelopeInput, setCatalogEnvelopeInput] = useState('')

  const main = useLiveResource(
    async (signal) => {
      const [eng, accs, pol] = await Promise.allSettled([
        apiGet<HostContainerEngineResponse>('/api/server/software/containers/engine', { signal }),
        apiGet<CtrAccountsResponse>('/api/server/software/containers/accounts', { signal }),
        apiGet<CtrPolicyResponse>('/api/server/software/containers/policy', { signal }),
      ])
      if (eng.status === 'rejected') throw eng.reason
      return {
        engineData: eng.value,
        accountsData: accs.status === 'fulfilled' ? accs.value : null,
        policyData: pol.status === 'fulfilled' ? pol.value : null,
        partFailure: [accs, pol].find(r => r.status === 'rejected')?.reason as unknown,
      }
    },
    { topics: ['state', 'job', 'host:services'] },
  )
  const engineData = main.data?.engineData ?? null
  const accountsData = main.data?.accountsData ?? null
  const policyData = main.data?.policyData ?? null
  const loading = main.loading
  const loadAll = main.reload
  const searchRegistry = chosenRegistry || policyData?.registries[0]?.host || 'docker.io'
  const selectedAccount =
    chosenAccount && accountsData?.accounts.some(a => a.username === chosenAccount)
      ? chosenAccount
      : (accountsData?.accounts[0]?.username ?? '')

  const scope = useLiveResource(
    (signal) =>
      selectedAccount
        ? apiGet<CtrScopeResponse>(
            `/api/server/software/containers/scope?account=${encodeURIComponent(selectedAccount)}`,
            { signal },
          )
        : Promise.resolve(null),
    { topics: ['state', 'job', 'host:services'], deps: [selectedAccount] },
  )
  const scopeData = scope.data
  const loadError = main.error ?? scope.error
  const error = loadError ? parseApiFailure(loadError, locale) : null
  const partError = main.data?.partFailure ? parseApiFailure(main.data.partFailure, locale) : null

  const savedPolicy = useMemo(
    () => (policyData ? { feedUrlDraft: policyData.feedUrl ?? '', revision: policyData.revision } : null),
    [policyData],
  )
  const policyForm = useLiveForm(savedPolicy, { feedUrlDraft: '', revision: '' })
  const feedUrlDraft = policyForm.values.feedUrlDraft
  const setFeedUrlDraft = (value: string) => policyForm.set('feedUrlDraft', value)

  // Dialogs pass the revision they opened with, so a concurrent change is refused instead of overwritten.
  // Answers whether the change was accepted: a dialog closes only then, so a refused one keeps what was typed.
  const runOp = async (action: Record<string, unknown>, okTitle: string, revision?: string, form?: FormHandle): Promise<boolean> => {
    if (!scopeData || !selectedAccount) return false
    try {
      const res = await apiPost<JobResult>('/api/server/software/containers/op', {
        account: selectedAccount,
        expectedRevision: revision ?? scopeData.revision,
        action,
      })
      if (res.job?.id) {
        setReceipt({ id: res.job.id, message: okTitle })
      }
      pushToast({ tone: 'ok', title: okTitle })
      await scope.reload()
      return true
    } catch (err) {
      if (form?.refuse(err)) return false
      const parsed = parseApiFailure(err, locale)
      pushToast({ tone: 'bad', title: translate(locale, 'xwhmSoftware.container.operationRefused'), description: parsed.message })
      return false
    }
  }

  const handleRegistrySearch = async () => {
    if (!selectedAccount || !searchTerm.trim()) return
    setSearching(true)
    try {
      const res = await apiGet<CtrSearchResponse>(
        `/api/server/software/containers/search?account=${encodeURIComponent(selectedAccount)}&registry=${encodeURIComponent(searchRegistry)}&term=${encodeURIComponent(searchTerm.trim())}`,
      )
      setSearchResults(res)
    } catch (err) {
      const parsed = parseApiFailure(err, locale)
      pushToast({ tone: 'bad', title: translate(locale, 'xwhmSoftware.container.registrySearchFailed'), description: parsed.message })
    } finally {
      setSearching(false)
    }
  }

  const handleSavePolicy = async () => {
    if (!policyData) return
    setSavingPolicy(true)
    try {
      await apiPost<CtrPolicyResponse>('/api/server/software/containers/policy', {
        expectedRevision: policyForm.values.revision,
        policy: {
          registries: policyData.registries,
          templates: policyData.templates,
          feedUrl: feedUrlDraft.trim() ? feedUrlDraft.trim() : null,
        },
      })
      policyForm.markSaved()
      await loadAll()
      pushToast({ tone: 'ok', title: translate(locale, 'xwhmSoftware.container.containerPolicySaved') })
    } catch (err) {
      const parsed = parseApiFailure(err, locale)
      pushToast({ tone: 'bad', title: translate(locale, 'xwhmSoftware.container.saveRefused'), description: parsed.message })
    } finally {
      setSavingPolicy(false)
    }
  }

  const handleImportCatalog = async () => {
    try {
      await apiPost<CtrPolicyResponse>('/api/server/software/containers/catalog', {
        envelope: catalogEnvelopeInput.trim() ? catalogEnvelopeInput.trim() : null,
        url: catalogUrlInput.trim() ? catalogUrlInput.trim() : null,
      })
      setCatalogEnvelopeOpen(false)
      void loadAll()
      pushToast({ tone: 'ok', title: translate(locale, 'xwhmSoftware.container.catalogFeedUpdated') })
    } catch (err) {
      const parsed = parseApiFailure(err, locale)
      pushToast({ tone: 'bad', title: translate(locale, 'xwhmSoftware.container.catalogImportFailed'), description: parsed.message })
    }
  }

  const accountSelector = (
    <div className="max-w-sm">
      <Field label={translate(locale, 'xwhmSoftware.container.workspaceAccount')}>
        {({ id, describedBy, invalid }) => (
          <Select
            id={id}
            ariaDescribedBy={describedBy}
            invalid={invalid}
            value={selectedAccount}
            onValueChange={val => {
              setSelectedAccount(val)
            }}
            placeholder={translate(locale, 'xwhmSoftware.common.selectAccount')}
            options={(accountsData?.accounts ?? []).map(a => ({
              value: a.username,
              label: a.username,
            }))}
          />
        )}
      </Field>
    </div>
  )

  const capability = engineData?.state === 'read' && !partError ? 'verified' : 'unavailable'

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        subtitle={translate(locale, 'xwhmSoftware.container.inspectHostPodmanDockerRuntime')}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state={capability} detail={containerReasonLabel(locale, engineData?.reason)} />}
        primaryAction={{
          label: translate(locale, 'common.refresh'),
          icon: <RefreshCw className="size-4" aria-hidden="true" />,
          onClick: () => void loadAll(),
        }}
      />

      <ApiErrorBanner error={error} onRetry={() => void loadAll()} locale={locale} />
      {partError && (
        <ErrorState
          tone="warn"
          title={t('states.partialDataTitle')}
          message={partError.message}
          unknownOutcome={partError.unknownOutcome}
          onRetry={() => void loadAll()}
        />
      )}
      {receipt && <JobReceiptBanner jobId={receipt.id} message={receipt.message} locale={locale} />}

      {loading && !engineData ? (
        <TableSkeleton rows={6} />
      ) : (
        <Tabs
          value={tab}
          onValueChange={v => setTab(v as typeof tab)}
          items={[
            {
              value: 'runtime',
              label: translate(locale, 'xwhmSoftware.container.hostRuntimes'),
              content: (
                <div className="space-y-6">
                  <Columns peers>
                    {(engineData?.engines ?? []).map(eng => (
                      <Card key={eng.engine}>
                        <CardHeader
                          title={containerEngineName(eng.engine)}
                          subtitle={eng.version ?? containerReasonLabel(locale, eng.reason, eng.engine)}
                          actions={<ServiceStateBadge state={eng.state} locale={locale} />}
                        />
                        <CardBody className="space-y-4">
                          {eng.facts ? (
                            <FactGrid
                              columns={2}
                              items={[
                                { id: 'runtime', label: translate(locale, 'xwhmSoftware.container.ociRuntime'), value: eng.facts.runtime ?? '—', technical: true },
                                { id: 'storage', label: translate(locale, 'xwhmSoftware.container.storageDriver'), value: eng.facts.storageDriver ?? '—', technical: true },
                                { id: 'cgroup', label: translate(locale, 'xwhmSoftware.container.cgroupVersion'), value: eng.facts.cgroupVersion ?? '—', technical: true },
                                {
                                  id: 'rootless',
                                  label: translate(locale, 'xwhmSoftware.container.rootlessSupport'),
                                  value: eng.facts.rootless === null ? '—' : eng.facts.rootless ? translate(locale, 'common.yes') : translate(locale, 'common.no'),
                                },
                                {
                                  id: 'images',
                                  label: translate(locale, 'xwhmSoftware.container.hostImages'),
                                  value: formatNumber(eng.images.length, locale),
                                },
                                {
                                  id: 'networks',
                                  label: translate(locale, 'xwhmSoftware.container.hostNetworks'),
                                  value: formatNumber(eng.networks.length, locale),
                                },
                                {
                                  id: 'volumes',
                                  label: translate(locale, 'xwhmSoftware.container.hostVolumes'),
                                  value: formatNumber(eng.volumes.length, locale),
                                },
                                {
                                  id: 'registries',
                                  label: translate(locale, 'xwhmSoftware.container.configuredRegistries'),
                                  value: eng.facts.registries.join(', ') || '—',
                                  technical: true,
                                },
                              ]}
                            />
                          ) : (
                            <EmptyState
                              title={translate(locale, 'xwhmSoftware.container.engineRuntimeFactsUnavailable', { engine: containerEngineName(eng.engine) })}
                              description={containerReasonLabel(locale, eng.reason, eng.engine)}
                            />
                          )}
                        </CardBody>
                      </Card>
                    ))}
                  </Columns>

                  {scopeData && (
                    <Card>
                      <CardHeader
                        title={translate(locale, 'xwhmSoftware.container.rootlessEngineMaintenance')}
                        actions={
                          <Button
                            size="sm"
                            variant="secondary"
                            disabled={!scopeData.actions.write}
                            onClick={() => void runOp({ op: 'engine.repair' }, translate(locale, 'xwhmSoftware.container.accountEngineRepaired'))}
                            leadingIcon={<Wrench className="size-4" aria-hidden="true" />}
                          >
                            {translate(locale, 'xwhmSoftware.container.repairAccountEngine')}
                          </Button>
                        }
                      />
                      <CardBody>{accountSelector}</CardBody>
                    </Card>
                  )}
                </div>
              ),
            },
            {
              value: 'images',
              label: translate(locale, 'xwhmSoftware.container.imagesRegistries'),
              content: (
                <div className="space-y-6">
                  <Card>
                    <CardHeader
                      title={translate(locale, 'xwhmSoftware.container.accountContainerImages')}
                      actions={
                        <div className="flex flex-wrap gap-2">
                          <Button
                            size="sm"
                            variant="secondary"
                            disabled={!scopeData?.actions.jobs}
                            onClick={() => openDialog(setPullOpen)}
                            leadingIcon={<Plus className="size-4" aria-hidden="true" />}
                          >
                            {translate(locale, 'xwhmSoftware.container.pullImage')}
                          </Button>
                          <Button
                            size="sm"
                            variant="secondary"
                            disabled={!scopeData?.actions.write}
                            onClick={() => openDialog(setLoginOpen)}
                          >
                            {translate(locale, 'xwhmSoftware.container.registryLogin')}
                          </Button>
                          <Button
                            size="sm"
                            variant="ghost"
                            disabled={!scopeData?.actions.write}
                            onClick={() => void runOp({ op: 'image.prune' }, translate(locale, 'xwhmSoftware.container.unusedImagesPruned'))}
                          >
                            {translate(locale, 'xwhmSoftware.container.pruneImages')}
                          </Button>
                        </div>
                      }
                    />
                    <CardBody className="space-y-4">
                      <div className="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-4 gap-4 items-end">
                        {accountSelector}
                        <Field label={translate(locale, 'xwhmSoftware.container.registry')}>
                          {({ id, describedBy }) => (
                            <Select
                              id={id}
                              ariaDescribedBy={describedBy}
                              value={searchRegistry}
                              onValueChange={setSearchRegistry}
                              options={Array.from(
                                new Set(['docker.io', 'ghcr.io', 'quay.io', ...(policyData?.registries.map(r => r.host) ?? [])]),
                              ).map(h => ({ value: h, label: h }))}
                            />
                          )}
                        </Field>
                        <Field label={translate(locale, 'xwhmSoftware.container.searchTerm')}>
                          {({ id, describedBy }) => (
                            <Input
                              id={id}
                              aria-describedby={describedBy}
                              technicalLtr
                              value={searchTerm}
                              onChange={e => setSearchTerm(e.target.value)}
                              placeholder="nginx"
                            />
                          )}
                        </Field>
                        <div>
                          <Button
                            variant="secondary"
                            loading={searching}
                            disabled={!selectedAccount || !searchTerm.trim()}
                            onClick={() => void handleRegistrySearch()}
                          >
                            {translate(locale, 'xwhmSoftware.container.searchRegistry')}
                          </Button>
                        </div>
                      </div>
                      {searchResults && searchResults.results.length > 0 && (
                        <DataTable
                          rows={searchResults.results}
                          getRowId={r => r.name}
                          getRowLabel={r => r.name}
                          searchable={false}
                          pageSize={5}
                          columns={[
                            { id: 'name', header: translate(locale, 'xwhmSoftware.container.image'), mobileRole: 'primary', cell: r => <Tech>{r.name}</Tech> },
                            { id: 'desc', header: translate(locale, 'xwhmSoftware.common.description'), cell: r => <span className="text-[13px] text-text-2">{r.description}</span> },
                            { id: 'stars', header: translate(locale, 'xwhmSoftware.container.stars'), align: 'end', numeric: true, cell: r => formatNumber(r.stars, locale) },
                            {
                              id: 'pull',
                              mobileRole: 'actions',
                              header: translate(locale, 'xwhmSoftware.container.action'),
                              align: 'end',
                              cell: r => (
                                <Button
                                  size="sm"
                                  variant="secondary"
                                  onClick={() => {
                                    setPullImageRef(`${searchResults.registry}/${r.name}`)
                                    openDialog(setPullOpen)
                                  }}
                                >
                                  {translate(locale, 'xwhmSoftware.container.pull')}
                                </Button>
                              ),
                            },
                          ]}
                        />
                      )}
                    </CardBody>
                  </Card>

                  <DataTable
                    rows={scopeData?.images ?? []}
                    getRowId={r => r.id}
                    getRowLabel={r => r.tags[0] ?? r.id.slice(0, 12)}
                    emptyTitle={translate(locale, 'xwhmSoftware.container.noImagesStoredAccount')}
                    columns={[
                      {
                        id: 'tags',
                        header: translate(locale, 'xwhmSoftware.container.tags'),
                        mobileRole: 'primary',
                        cell: r => (r.tags.length > 0 ? <Tech>{r.tags.join(', ')}</Tech> : <Tech>{r.id.slice(0, 12)}</Tech>),
                      },
                      {
                        id: 'id',
                        header: translate(locale, 'xwhmSoftware.container.digest'),
                        cell: r => <Tech>{r.id.slice(0, 16)}</Tech>,
                      },
                      {
                        id: 'size',
                        header: translate(locale, 'xwhmSoftware.common.size'),
                        align: 'end',
                        numeric: true,
                        cell: r => (r.size ? <Tech>{r.size}</Tech> : '—'),
                      },
                      {
                        id: 'actions',
                        header: translate(locale, 'common.actions'),
                        align: 'end',
                        mobileRole: 'actions',
                        cell: r => (
                          <Button
                            size="sm"
                            variant="danger"
                            disabled={!scopeData?.actions.write}
                            onClick={() => void runOp({ op: 'image.remove', id: r.id }, translate(locale, 'xwhmSoftware.container.imageRemoved'))}
                            leadingIcon={<Trash2 className="size-3.5" aria-hidden="true" />}
                          >
                            {translate(locale, 'xwhmSoftware.common.remove')}
                          </Button>
                        ),
                      },
                    ]}
                  />
                </div>
              ),
            },
            {
              value: 'storage',
              label: translate(locale, 'xwhmSoftware.container.networksVolumes'),
              content: (
                <div className="space-y-6">
                  <Card>
                    <div className="flex flex-wrap items-end justify-between gap-4">
                      {accountSelector}
                      <div className="flex flex-wrap gap-2">
                        <Button size="sm" variant="secondary" disabled={!scopeData?.actions.write} onClick={() => openDialog(setNetworkOpen)}>
                          {translate(locale, 'xwhmSoftware.container.createNetwork')}
                        </Button>
                        <Button
                          size="sm"
                          variant="ghost"
                          disabled={!scopeData?.actions.write}
                          onClick={() => void runOp({ op: 'network.prune' }, translate(locale, 'xwhmSoftware.container.unusedNetworksPruned'))}
                        >
                          {translate(locale, 'xwhmSoftware.container.pruneNetworks')}
                        </Button>
                        <Button size="sm" variant="secondary" disabled={!scopeData?.actions.write} onClick={() => openDialog(setVolumeOpen)}>
                          {translate(locale, 'xwhmSoftware.container.createVolume')}
                        </Button>
                        <Button
                          size="sm"
                          variant="ghost"
                          disabled={!scopeData?.actions.write}
                          onClick={() => void runOp({ op: 'volume.prune' }, translate(locale, 'xwhmSoftware.container.unusedVolumesPruned'))}
                        >
                          {translate(locale, 'xwhmSoftware.container.pruneVolumes')}
                        </Button>
                      </div>
                    </div>
                  </Card>

                  <DataTable
                    rows={scopeData?.networks ?? []}
                    getRowId={n => n.name}
                    getRowLabel={n => n.name}
                    emptyTitle={translate(locale, 'xwhmSoftware.container.noCustomAccountNetworks')}
                    columns={[
                      { id: 'name', header: translate(locale, 'xwhmSoftware.container.network'), mobileRole: 'primary', cell: n => <Tech>{n.name}</Tech> },
                      { id: 'driver', header: translate(locale, 'xwhmSoftware.container.driver'), cell: n => n.driver ?? '—' },
                      { id: 'subnets', header: translate(locale, 'xwhmSoftware.container.subnets'), cell: n => <Tech>{n.subnets.join(', ') || '—'}</Tech> },
                      {
                        id: 'actions',
                        mobileRole: 'actions',
                        header: translate(locale, 'common.actions'),
                        align: 'end',
                        cell: n => (
                          <Button
                            size="sm"
                            variant="danger"
                            disabled={!scopeData?.actions.write}
                            onClick={() => void runOp({ op: 'network.remove', name: n.name }, translate(locale, 'xwhmSoftware.container.networkRemoved'))}
                          >
                            {translate(locale, 'xwhmSoftware.common.remove')}
                          </Button>
                        ),
                      },
                    ]}
                  />

                  <DataTable
                    rows={scopeData?.volumes ?? []}
                    getRowId={v => v.name}
                    getRowLabel={v => v.name}
                    emptyTitle={translate(locale, 'xwhmSoftware.container.noVolumesAccount')}
                    columns={[
                      { id: 'name', header: translate(locale, 'xwhmSoftware.container.volume'), mobileRole: 'primary', cell: v => <Tech>{v.name}</Tech> },
                      { id: 'driver', header: translate(locale, 'xwhmSoftware.container.driver'), cell: v => <Tech>{v.driver}</Tech> },
                      {
                        id: 'actions',
                        mobileRole: 'actions',
                        header: translate(locale, 'common.actions'),
                        align: 'end',
                        cell: v => (
                          <Button
                            size="sm"
                            variant="danger"
                            disabled={!scopeData?.actions.write}
                            onClick={() => void runOp({ op: 'volume.remove', name: v.name }, translate(locale, 'xwhmSoftware.container.volumeRemoved'))}
                          >
                            {translate(locale, 'xwhmSoftware.common.remove')}
                          </Button>
                        ),
                      },
                    ]}
                  />
                </div>
              ),
            },
            {
              value: 'policy',
              label: translate(locale, 'xwhmSoftware.container.policyCatalog'),
              content: policyData ? (
                <div className="space-y-6">
                  <Card>
                    <CardHeader
                      title={translate(locale, 'xwhmSoftware.container.containerTrustPolicySignedCatalog')}
                      actions={
                        <div className="flex flex-wrap gap-2">
                          <Button size="sm" variant="secondary" disabled={!policyData?.actions.importCatalog} onClick={() => setCatalogEnvelopeOpen(true)}>
                            {translate(locale, 'xwhmSoftware.container.importSignedCatalog')}
                          </Button>
                          <Button size="sm" variant="primary" loading={savingPolicy} disabled={!policyData?.actions.save} onClick={() => void handleSavePolicy()}>
                            {translate(locale, 'xwhmSoftware.container.savePolicy')}
                          </Button>
                        </div>
                      }
                    />
                    <CardBody className="space-y-4">
                      <LiveFormNotice form={policyForm} />
                      {!policyData.actions.save && (
                        <p role="note" className="text-sm text-muted">
                          {translate(locale, 'xwhmSoftware.container.serverReadsContainersButCannotChange')}
                        </p>
                      )}
                      <FactGrid
                        columns={3}
                        items={[
                          { id: 'src', label: translate(locale, 'xwhmSoftware.container.catalogSource'), value: stateLabel(locale, policyData.catalog.source) },
                          {
                            id: 'seq',
                            label: translate(locale, 'xwhmSoftware.container.sequence'),
                            value: policyData.catalog.sequence !== null ? String(policyData.catalog.sequence) : '—',
                          },
                          { id: 'exp', label: translate(locale, 'xwhmSoftware.container.expires'), value: <TimestampCell value={policyData.catalog.expiresAt} locale={locale} /> },
                          { id: 'cfg', label: translate(locale, 'xwhmSoftware.container.policyPath'), value: policyData.configPath, technical: true },
                          { id: 'stk', label: translate(locale, 'xwhmSoftware.container.stackRoot'), value: policyData.stackPath, technical: true },
                        ]}
                      />
                      <div className="max-w-lg">
                        <Field label={translate(locale, 'xwhmSoftware.container.signedCatalogFeedUrl')}>
                          {({ id, describedBy }) => (
                            <Input
                              id={id}
                              aria-describedby={describedBy}
                              technicalLtr
                              value={feedUrlDraft}
                              onChange={e => setFeedUrlDraft(e.target.value)}
                              placeholder="https://..."
                            />
                          )}
                        </Field>
                      </div>
                    </CardBody>
                  </Card>

                  <DataTable
                    rows={policyData.registries}
                    getRowId={r => r.host}
                    getRowLabel={r => r.host}
                    searchable={false}
                    emptyTitle={translate(locale, 'xwhmSoftware.container.noTrustedRegistriesConfigured')}
                    columns={[
                      { id: 'host', header: translate(locale, 'xwhmSoftware.container.registryHost'), mobileRole: 'primary', cell: r => <Tech>{r.host}</Tech> },
                      { id: 'ns', header: translate(locale, 'xwhmSoftware.container.namespace'), cell: r => r.namespace ? <Tech>{r.namespace}</Tech> : '—' },
                      { id: 'mirror', header: translate(locale, 'xwhmSoftware.container.mirror'), cell: r => r.mirror ? <Tech>{r.mirror}</Tech> : '—' },
                    ]}
                  />
                </div>
              ) : (
                <EmptyState title={translate(locale, 'xwhmSoftware.container.policyDataUnavailable')} />
              ),
            },
          ]}
        />
      )}

      <Dialog
        open={pullOpen}
        onOpenChange={setPullOpen}
        title={translate(locale, 'xwhmSoftware.container.pullContainerImage')}
        footer={
          <div className="flex justify-end gap-2">
            <Button variant="ghost" onClick={() => setPullOpen(false)}>{translate(locale, 'common.cancel')}</Button>
            <Button
              variant="primary"
              onClick={async () => {
                if (!await runOp({ op: 'image.pull', image: pullImageRef.trim() }, translate(locale, 'xwhmSoftware.container.imagePullQueued'), dialogRevision)) return
                setPullOpen(false)
                setPullImageRef('')
              }}
            >
              {translate(locale, 'xwhmSoftware.container.pull')}
            </Button>
          </div>
        }
      >
        <Field label={translate(locale, 'xwhmSoftware.container.imageReference')} required>
          {({ id, describedBy }) => (
            <Input
              id={id}
              aria-describedby={describedBy}
              technicalLtr
              value={pullImageRef}
              onChange={e => setPullImageRef(e.target.value)}
              placeholder="docker.io/library/nginx:alpine"
            />
          )}
        </Field>
      </Dialog>

      <Dialog
        open={loginOpen}
        onOpenChange={setLoginOpen}
        title={translate(locale, 'xwhmSoftware.container.registryLogin')}
        footer={
          <div className="flex justify-end gap-2">
            <Button variant="ghost" onClick={() => setLoginOpen(false)}>{translate(locale, 'common.cancel')}</Button>
            <Button
              variant="primary"
              onClick={async () => {
                const stored = await runOp(
                  { op: 'registry.login', host: loginHost.trim(), username: loginUser.trim(), password: loginPassword },
                  translate(locale, 'xwhmSoftware.container.registryCredentialsStored'),
                  dialogRevision,
                )
                if (!stored) return
                setLoginPassword('')
                setLoginOpen(false)
              }}
            >
              {translate(locale, 'xwhmSoftware.container.sign')}
            </Button>
          </div>
        }
      >
        <div className="space-y-4">
          <Field label={translate(locale, 'xwhmSoftware.container.registryHost')} required>
            {({ id, describedBy }) => <Input id={id} aria-describedby={describedBy} technicalLtr value={loginHost} onChange={e => setLoginHost(e.target.value)} placeholder="ghcr.io" />}
          </Field>
          <Field label={translate(locale, 'xwhmSoftware.common.username')} required>
            {({ id, describedBy }) => <Input id={id} aria-describedby={describedBy} technicalLtr value={loginUser} onChange={e => setLoginUser(e.target.value)} />}
          </Field>
          <Field label={translate(locale, 'xwhmSoftware.container.passwordToken')} required>
            {({ id, describedBy }) => <Input id={id} aria-describedby={describedBy} type="password" allowPasswordToggle value={loginPassword} onChange={e => setLoginPassword(e.target.value)} />}
          </Field>
        </div>
      </Dialog>

      <Dialog
        open={networkOpen}
        onOpenChange={setNetworkOpen}
        title={translate(locale, 'xwhmSoftware.container.createAccountNetwork')}
        footer={
          <div className="flex justify-end gap-2">
            <Button variant="ghost" onClick={() => setNetworkOpen(false)}>{translate(locale, 'common.cancel')}</Button>
            <Button
              variant="primary"
              onClick={async () => {
                const created = await runOp(
                  {
                    op: 'network.create',
                    name: networkName.trim(),
                    subnet: networkSubnet.trim() ? networkSubnet.trim() : null,
                    gateway: null,
                    range: null,
                    ipv6Subnet: null,
                    labels: [],
                  },
                  translate(locale, 'xwhmSoftware.container.networkCreated'),
                  dialogRevision,
                )
                if (!created) return
                setNetworkOpen(false)
                setNetworkName('')
                setNetworkSubnet('')
              }}
            >
              {translate(locale, 'common.create')}
            </Button>
          </div>
        }
      >
        <div className="space-y-4">
          <Field label={translate(locale, 'xwhmSoftware.container.networkName')} required>
            {({ id, describedBy }) => <Input id={id} aria-describedby={describedBy} technicalLtr value={networkName} onChange={e => setNetworkName(e.target.value)} placeholder="app-net" />}
          </Field>
          <Field label={translate(locale, 'xwhmSoftware.container.subnetCidrOptional')} problem={isNetwork(networkSubnet.trim()) ? null : t('forms.network')}>
            {({ id, describedBy }) => <Input id={id} aria-describedby={describedBy} technicalLtr value={networkSubnet} onChange={e => setNetworkSubnet(e.target.value)} placeholder="10.89.10.0/24" />}
          </Field>
        </div>
      </Dialog>

      <Dialog
        open={volumeOpen}
        onOpenChange={setVolumeOpen}
        title={translate(locale, 'xwhmSoftware.container.createAccountVolume')}
        footer={
          <div className="flex justify-end gap-2">
            <Button variant="ghost" onClick={() => setVolumeOpen(false)}>{translate(locale, 'common.cancel')}</Button>
            <Button
              variant="primary"
              onClick={async () => {
                const created = await runOp(
                  { op: 'volume.create', name: volumeName.trim(), options: [], labels: [] },
                  translate(locale, 'xwhmSoftware.container.volumeCreated'),
                  dialogRevision,
                )
                if (!created) return
                setVolumeOpen(false)
                setVolumeName('')
              }}
            >
              {translate(locale, 'common.create')}
            </Button>
          </div>
        }
      >
        <Field label={translate(locale, 'xwhmSoftware.container.volumeName')} required>
          {({ id, describedBy }) => <Input id={id} aria-describedby={describedBy} technicalLtr value={volumeName} onChange={e => setVolumeName(e.target.value)} placeholder="app-data" />}
        </Field>
      </Dialog>

      <Dialog
        open={catalogEnvelopeOpen}
        onOpenChange={setCatalogEnvelopeOpen}
        title={translate(locale, 'xwhmSoftware.container.importSignedCatalog')}
        footer={
          <div className="flex justify-end gap-2">
            <Button variant="ghost" onClick={() => setCatalogEnvelopeOpen(false)}>{translate(locale, 'common.cancel')}</Button>
            <Button
              variant="primary"
              disabled={!policyData?.actions.importCatalog || (!catalogUrlInput.trim() && !catalogEnvelopeInput.trim())}
              onClick={() => void handleImportCatalog()}
            >
              {translate(locale, 'xwhmSoftware.container.import')}
            </Button>
          </div>
        }
      >
        <div className="space-y-4">
          <Field label={translate(locale, 'xwhmSoftware.container.feedUrl')}>
            {({ id, describedBy }) => <Input id={id} aria-describedby={describedBy} technicalLtr value={catalogUrlInput} onChange={e => setCatalogUrlInput(e.target.value)} placeholder="https://..." />}
          </Field>
          <Field label={translate(locale, 'xwhmSoftware.container.signedEnvelopeJsonOptional')}>
            {({ id, describedBy }) => (
              <textarea
                id={id}
                aria-describedby={describedBy}
                dir="ltr"
                rows={5}
                className="ds-input font-mono text-[13px] min-h-[120px] py-2"
                value={catalogEnvelopeInput}
                onChange={e => setCatalogEnvelopeInput(e.target.value)}
              />
            )}
          </Field>
        </div>
      </Dialog>
    </div>
  )
}
