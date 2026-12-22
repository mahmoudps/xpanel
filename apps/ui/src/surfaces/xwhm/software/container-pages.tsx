import { Box, Play, Plus, RefreshCw, RotateCw, Square, Terminal, Trash2, Wrench } from 'lucide-react'
import { useMemo, useState } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Card, CardBody, CardHeader } from '../../../components/Card.tsx'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { DataTable, type DataTableColumn } from '../../../components/DataTable.tsx'
import { Dialog } from '../../../components/Dialog.tsx'
import { Drawer } from '../../../components/Drawer.tsx'
import { EmptyState } from '../../../components/EmptyState.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Field } from '../../../components/Field.tsx'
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
import { containerReasonLabel } from '../../../lib/container-reasons.ts'
import { formatNumber, toAsciiDigits } from '../../../lib/formatters.ts'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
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
import { stateLabel } from '../../../lib/state-labels.ts'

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
        title: bi(locale, 'Missing engine revision', 'مراجعة المحرك غير متوفرة'),
        description: bi(locale, 'Refresh the page before running container actions.', 'حدث الصفحة قبل تنفيذ إجراءات الحاوية.'),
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
        message: biTpl(locale, 'Container {action} submitted for {name}.', 'تم إرسال أمر {action} للحاوية {name}.', {
          action,
          name: row.name,
        }),
      })
    }
    pushToast({
      tone: 'ok',
      title: bi(locale, 'Container action queued', 'تمت جدولة إجراء الحاوية'),
    })
    await loadAll()
  }

  const startHostContainer = async (row: HostFlatRow) => {
    setStartingHost(row.id)
    try {
      await runHostAction(row, 'start')
    } catch (err) {
      const parsed = parseApiFailure(err, locale)
      pushToast({ tone: 'bad', title: bi(locale, 'Operation refused', 'تم رفض العملية'), description: parsed.message })
    } finally {
      setStartingHost(null)
    }
  }

  // Dialogs pass the revision they opened with, so a concurrent change is refused instead of overwritten.
  const runAccountOp = async (action: Record<string, unknown>, okTitle: string, revision?: string) => {
    if (!scopeData || !selectedAccount) return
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
    } catch (err) {
      const parsed = parseApiFailure(err, locale)
      pushToast({ tone: 'bad', title: bi(locale, 'Operation refused', 'تم رفض العملية'), description: parsed.message })
    }
  }

  const handleConfirmStackOp = async () => {
    if (!pendingStackOp) return
    await runAccountOp(
      { op: pendingStackOp.op, name: pendingStackOp.name },
      biTpl(locale, 'Stack {name}: {op}', 'المكدس {name}: {op}', {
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
      await runAccountOp(
        {
          op: 'stack.save',
          name: stackName.trim(),
          yaml: stackYaml,
          env: stackEnv.trim() ? stackEnv : null,
          notes: stackNotes.trim(),
          template: stackTemplate === '__custom__' ? null : stackTemplate,
        },
        biTpl(locale, 'Stack {name} saved.', 'تم حفظ المكدس {name}.', { name: stackName.trim() }),
        dialogRevision,
      )
      setStackEditorOpen(false)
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
      await runAccountOp(
        {
          op: 'app.install',
          app: installAppId,
          name: installReleaseName.trim(),
          version: installVersion.trim(),
          bind: installBind,
          port: Number.parseInt(installPort, 10) || 8080,
          memoryMb: null,
          cpuPercent: null,
        },
        biTpl(locale, 'Application {name} installed.', 'تم تثبيت التطبيق {name}.', { name: installReleaseName.trim() }),
        dialogRevision,
      )
      setInstallAppOpen(false)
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
      pushToast({ tone: 'bad', title: bi(locale, 'Unable to read container', 'تعذر قراءة الحاوية'), description: parsed.message })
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
      pushToast({ tone: 'bad', title: bi(locale, 'Unable to load stack logs', 'تعذر تحميل سجلات المكدس'), description: parsed.message })
    }
  }

  const hostColumns: readonly DataTableColumn<HostFlatRow>[] = [
    {
      id: 'name',
      header: bi(locale, 'Container', 'الحاوية'),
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
      header: bi(locale, 'Engine', 'المحرك'),
      mobileRole: 'secondary',
      sortValue: r => r.engine,
      cell: r => <StatusBadge tone="info" label={r.engine} />,
    },
    {
      id: 'image',
      header: bi(locale, 'Image', 'الصورة'),
      sortValue: r => r.image,
      cell: r => <Tech>{r.image}</Tech>,
    },
    {
      id: 'state',
      header: bi(locale, 'State', 'الحالة'),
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
      header: bi(locale, 'Ports', 'المنافذ'),
      cell: r => (r.ports.length > 0 ? <Tech>{r.ports.join(', ')}</Tech> : <span className="text-muted">—</span>),
    },
    {
      id: 'actions',
      header: bi(locale, 'Actions', 'إجراءات'),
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
              {bi(locale, 'Start', 'تشغيل')}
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
                {bi(locale, 'Restart', 'إعادة تشغيل')}
              </Button>
              <Button
                size="sm"
                variant="danger"
                disabled={!hostData?.actions.lifecycle || !r.revision}
                onClick={() => setPendingHostOp({ row: r, action: 'stop' })}
                leadingIcon={<Square className="size-3.5" aria-hidden="true" />}
              >
                {bi(locale, 'Stop', 'إيقاف')}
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
      header: bi(locale, 'Stack', 'المكدس'),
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
      header: bi(locale, 'Services', 'الخدمات'),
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
      header: bi(locale, 'Updated', 'آخر تحديث'),
      cell: s => <TimestampCell value={s.updatedAt} locale={locale} />,
    },
    {
      id: 'actions',
      header: bi(locale, 'Actions', 'إجراءات'),
      align: 'end',
      mobileRole: 'actions',
      cell: s => (
        <div className="flex flex-wrap justify-end gap-1">
          <Button size="sm" variant="ghost" onClick={() => openStackLogs(s.name)}>
            {bi(locale, 'Logs', 'السجلات')}
          </Button>
          <Button size="sm" variant="ghost" disabled={!scopeData?.actions.write} onClick={() => openEditStack(s)}>
            {bi(locale, 'Edit', 'تعديل')}
          </Button>
          <Button
            size="sm"
            variant="secondary"
            disabled={!scopeData?.actions.write}
            onClick={() => setPendingStackOp({ name: s.name, op: 'stack.restart' })}
          >
            {bi(locale, 'Restart', 'إعادة تشغيل')}
          </Button>
          <Button
            size="sm"
            variant="secondary"
            disabled={!scopeData?.actions.jobs}
            onClick={() => setPendingStackOp({ name: s.name, op: 'stack.update' })}
          >
            {bi(locale, 'Update', 'تحديث')}
          </Button>
          <Button
            size="sm"
            variant="danger"
            disabled={!scopeData?.actions.write}
            onClick={() => setPendingStackOp({ name: s.name, op: 'stack.remove' })}
          >
            {bi(locale, 'Remove', 'إزالة')}
          </Button>
        </div>
      ),
    },
  ]

  const statColumns: readonly DataTableColumn<CtrStatRow>[] = [
    {
      id: 'name',
      header: bi(locale, 'Container', 'الحاوية'),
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
      header: bi(locale, 'State', 'الحالة'),
      cell: r => <ServiceStateBadge state={r.state} locale={locale} />,
    },
    {
      id: 'cpu',
      header: bi(locale, 'CPU', 'المعالج'),
      align: 'end',
      numeric: true,
      cell: r => <Tech>{r.cpu}</Tech>,
    },
    {
      id: 'memory',
      header: bi(locale, 'Memory', 'الذاكرة'),
      align: 'end',
      numeric: true,
      cell: r => <Tech>{r.memory}</Tech>,
    },
    {
      id: 'network',
      header: bi(locale, 'Network I/O', 'حركة الشبكة'),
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
          label: bi(locale, 'Refresh', 'تحديث'),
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
              label: bi(locale, 'Host Containers', 'حاويات الخادم'),
              content: (
                <div className="space-y-6">
                  <DataTable
                    rows={hostRows}
                    columns={hostColumns}
                    getRowId={r => `${r.engine}:${r.id}`}
                    getRowLabel={r => r.name}
                    searchPlaceholder={bi(locale, 'Filter containers or images…', 'تصفية الحاويات أو الصور…')}
                    searchMatcher={(r, q) =>
                      r.name.toLowerCase().includes(q) ||
                      r.image.toLowerCase().includes(q) ||
                      r.engine.toLowerCase().includes(q)
                    }
                    emptyTitle={bi(locale, 'No host containers found', 'لا توجد حاويات على الخادم')}
                    emptyDescription={bi(
                      locale,
                      'Host Podman and Docker engines reported zero containers.',
                      'لم تبلغ محركات Podman وDocker على الخادم عن أي حاويات.',
                    )}
                  />
                  {hostData && (
                    <StatStrip
                      items={[
                        {
                          id: 'engines',
                          label: bi(locale, 'Engines detected', 'المحركات المكتشفة'),
                          value: formatNumber(hostData.engines.filter(e => e.state === 'read').length, locale),
                          helper: hostData.engines.map(e => `${e.engine}: ${e.version ?? stateLabel(locale, e.state)}`).join(' · '),
                        },
                        {
                          id: 'total',
                          label: bi(locale, 'Containers', 'الحاويات'),
                          value: formatNumber(hostRows.length, locale),
                        },
                        {
                          id: 'running',
                          label: bi(locale, 'Running', 'قيد التشغيل'),
                          value: formatNumber(totalHostRunning, locale),
                          badge: { tone: totalHostRunning > 0 ? 'ok' : 'neutral', label: bi(locale, 'Active', 'نشط') },
                        },
                        {
                          id: 'observed',
                          label: bi(locale, 'Last observed', 'آخر رصد'),
                          value: <TimestampCell value={hostData.observedAt} locale={locale} />,
                        },
                      ]}
                    />
                  )}
                </div>
              ),
            },
            {
              value: 'accounts',
              label: bi(locale, 'Account Stacks & Workspaces', 'مكدسات ومساحات الحسابات'),
              content: (
                <div className="space-y-6">
                  {scopeLoading ? (
                    <TableSkeleton rows={4} />
                  ) : (
                    <>
                      {scopeData && !scopeData.actions.write && (
                        <p role="note" className="text-sm text-muted">
                          {bi(
                            locale,
                            'This server reads containers but cannot change them. Start, stop and edit them on the server itself.',
                            'يقرأ هذا الخادم الحاويات ولا يستطيع تغييرها. شغّلها وأوقفها وعدّلها على الخادم نفسه.',
                          )}
                        </p>
                      )}
                      <DataTable
                        rows={scopeData?.stacks ?? []}
                        columns={stackColumns}
                        getRowId={s => s.name}
                        getRowLabel={s => s.name}
                        searchPlaceholder={bi(locale, 'Filter stacks…', 'تصفية المكدسات…')}
                        searchMatcher={(s, q) => s.name.toLowerCase().includes(q) || (s.app ?? '').toLowerCase().includes(q)}
                        toolbarExtra={
                          <>
                            <div className="w-56">
                              <Select
                                ariaLabel={bi(locale, 'Account', 'الحساب')}
                                value={selectedAccount}
                                onValueChange={setSelectedAccount}
                                placeholder={bi(locale, 'Select an account', 'اختر حساباً')}
                                options={(accountsData?.accounts ?? []).map(acc => ({
                                  value: acc.username,
                                  label: `${acc.username} (${formatNumber(acc.stacks, locale)} / ${formatNumber(acc.running, locale)})`,
                                }))}
                              />
                            </div>
                            {accountsData?.version && (
                              <span className="text-[12px] leading-[18px] text-muted">
                                {biTpl(locale, 'Runtime version: {ver}', 'إصدار بيئة التشغيل: {ver}', { ver: accountsData.version })}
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
                                {bi(locale, 'Install Catalog App', 'تثبيت تطبيق من الدليل')}
                              </Button>
                            )}
                            <Button
                              size="sm"
                              variant="primary"
                              disabled={!scopeData?.actions.write}
                              onClick={() => openEditStack()}
                              leadingIcon={<Plus className="size-4" aria-hidden="true" />}
                            >
                              {bi(locale, 'New Stack', 'مكدس جديد')}
                            </Button>
                          </>
                        }
                        emptyTitle={bi(locale, 'No Compose stacks in this account', 'لا توجد مكدسات Compose في هذا الحساب')}
                      />

                      {scopeData && (
                        <DataTable
                          rows={scopeData.stats}
                          columns={statColumns}
                          getRowId={r => r.id}
                          getRowLabel={r => r.name}
                          searchPlaceholder={bi(locale, 'Filter running stats…', 'تصفية إحصاءات التشغيل…')}
                          searchMatcher={(r, q) => r.name.toLowerCase().includes(q)}
                          emptyTitle={bi(locale, 'No active rootless containers', 'لا توجد حاويات معزولة نشطة')}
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
        open={Boolean(pendingHostOp)}
        onOpenChange={open => {
          if (!open) setPendingHostOp(null)
        }}
        title={
          pendingHostOp?.action === 'stop'
            ? bi(locale, 'Stop this container?', 'إيقاف هذه الحاوية؟')
            : bi(locale, 'Restart this container?', 'إعادة تشغيل هذه الحاوية؟')
        }
        description={
          pendingHostOp?.action === 'stop'
            ? bi(locale, 'What it serves goes offline until you start it again.', 'يتوقف ما تقدمه حتى تشغّلها من جديد.')
            : bi(locale, 'What it serves is offline for a moment while it restarts.', 'يتوقف ما تقدمه للحظات أثناء إعادة التشغيل.')
        }
        confirmLabel={pendingHostOp?.action === 'stop' ? bi(locale, 'Stop', 'إيقاف') : bi(locale, 'Restart', 'إعادة تشغيل')}
        targetLabel={pendingHostOp?.row.name}
        destructive={pendingHostOp?.action === 'stop'}
        onConfirm={async () => {
          if (pendingHostOp) await runHostAction(pendingHostOp.row, pendingHostOp.action)
        }}
      />

      <ConfirmDialog
        open={Boolean(pendingStackOp)}
        onOpenChange={open => {
          if (!open) setPendingStackOp(null)
        }}
        title={
          pendingStackOp?.op === 'stack.remove'
            ? bi(locale, 'Remove this stack?', 'إزالة هذا المكدس؟')
            : pendingStackOp?.op === 'stack.update'
              ? bi(locale, 'Update this stack?', 'تحديث هذا المكدس؟')
              : bi(locale, 'Restart this stack?', 'إعادة تشغيل هذا المكدس؟')
        }
        description={
          pendingStackOp?.op === 'stack.remove'
            ? bi(locale, 'Its containers stop and its definition is deleted. This cannot be undone.', 'تتوقف حاوياته ويُحذف تعريفه. لا يمكن التراجع.')
            : pendingStackOp?.op === 'stack.update'
              ? bi(locale, 'The newest images are downloaded and the stack restarts, so what it serves is offline for a moment. This cannot be undone.', 'تُنزَّل أحدث الصور ويُعاد تشغيل المكدس، فيتوقف ما يقدمه للحظات. لا يمكن التراجع.')
              : bi(locale, 'What it serves is offline for a moment while it restarts.', 'يتوقف ما يقدمه للحظات أثناء إعادة التشغيل.')
        }
        confirmLabel={
          pendingStackOp?.op === 'stack.remove'
            ? bi(locale, 'Remove', 'إزالة')
            : pendingStackOp?.op === 'stack.update'
              ? bi(locale, 'Update', 'تحديث')
              : bi(locale, 'Restart', 'إعادة تشغيل')
        }
        targetLabel={pendingStackOp?.name}
        destructive={pendingStackOp?.op === 'stack.remove'}
        onConfirm={handleConfirmStackOp}
      />

      <Dialog
        open={stackEditorOpen}
        onOpenChange={setStackEditorOpen}
        title={bi(locale, 'Save Compose Stack', 'حفظ مكدس Compose')}
        description={bi(
          locale,
          'Define the Compose YAML, optional environment overrides, and notes for the selected account.',
          'حدد ملف Compose YAML ومتغيرات البيئة الاختيارية والملاحظات للحساب المحدد.',
        )}
        footer={
          <div className="flex justify-end gap-2">
            <Button variant="ghost" onClick={() => setStackEditorOpen(false)}>
              {bi(locale, 'Cancel', 'إلغاء')}
            </Button>
            <Button
              variant="primary"
              loading={savingStack}
              disabled={!scopeData?.actions.write || !stackName.trim() || !stackYaml.trim()}
              onClick={() => void handleSaveStack()}
            >
              {bi(locale, 'Save Stack', 'حفظ المكدس')}
            </Button>
          </div>
        }
      >
        <div className="space-y-4">
          <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
            <Field label={bi(locale, 'Stack Name', 'اسم المكدس')} required>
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
            <Field label={bi(locale, 'Template', 'القالب')}>
              {({ id, describedBy, invalid }) => (
                <Select
                  id={id}
                  ariaDescribedBy={describedBy}
                  invalid={invalid}
                  value={stackTemplate}
                  onValueChange={applyTemplate}
                  options={[
                    { value: '__custom__', label: bi(locale, 'Custom YAML', 'ملف YAML مخصص') },
                    ...(policyData?.templates ?? []).map(t => ({ value: t.name, label: `${t.name} — ${t.description}` })),
                  ]}
                />
              )}
            </Field>
          </div>
          <Field label={bi(locale, 'Compose YAML', 'محتوى Compose YAML')} required>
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
          <Field label={bi(locale, 'Environment (.env)', 'متغيرات البيئة (.env)')}>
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
          <Field label={bi(locale, 'Notes', 'ملاحظات')}>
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
        title={bi(locale, 'Install Catalog Application', 'تثبيت تطبيق من الدليل')}
        footer={
          <div className="flex justify-end gap-2">
            <Button variant="ghost" onClick={() => setInstallAppOpen(false)}>
              {bi(locale, 'Cancel', 'إلغاء')}
            </Button>
            <Button
              variant="primary"
              loading={installingApp}
              disabled={!scopeData?.actions.write || !installAppId || !installReleaseName.trim() || !installVersion.trim()}
              onClick={() => void handleInstallApp()}
            >
              {bi(locale, 'Install', 'تثبيت')}
            </Button>
          </div>
        }
      >
        <div className="space-y-4">
          <Field label={bi(locale, 'Catalog App', 'التطبيق')} required>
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
            <Field label={bi(locale, 'Stack Name', 'اسم المكدس')} required>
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
            <Field label={bi(locale, 'Version Tag', 'وسم الإصدار')} required>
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
            <Field label={bi(locale, 'Bind Address', 'عنوان الربط')}>
              {({ id, describedBy }) => (
                <Select
                  id={id}
                  ariaDescribedBy={describedBy}
                  value={installBind}
                  onValueChange={v => setInstallBind(v === '0.0.0.0' ? '0.0.0.0' : '127.0.0.1')}
                  options={[
                    { value: '127.0.0.1', label: bi(locale, '127.0.0.1 (Loopback)', '127.0.0.1 (محلي فقط)') },
                    { value: '0.0.0.0', label: bi(locale, '0.0.0.0 (Public)', '0.0.0.0 (عام)') },
                  ]}
                />
              )}
            </Field>
            <Field label={bi(locale, 'Host Port', 'منفذ الخادم')} required>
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
        title={detailTarget ? detailTarget.name : bi(locale, 'Container Details', 'تفاصيل الحاوية')}
        description={detailTarget?.image}
      >
        {detailTarget && (
          <div className="space-y-6">
            <FactGrid
              columns={2}
              items={[
                { id: 'state', label: bi(locale, 'State', 'الحالة'), value: <ServiceStateBadge state={detailTarget.state} locale={locale} /> },
                { id: 'id', label: bi(locale, 'ID', 'المعرف'), value: detailTarget.id.slice(0, 16), technical: true },
                { id: 'ips', label: bi(locale, 'IPs', 'عناوين IP'), value: detailTarget.ips.join(', ') || '—', technical: true },
                { id: 'ports', label: bi(locale, 'Ports', 'المنافذ'), value: detailTarget.ports.join(', ') || '—', technical: true },
                { id: 'restart', label: bi(locale, 'Restart Policy', 'سياسة إعادة التشغيل'), value: detailTarget.restart ?? '—', technical: true },
                { id: 'started', label: bi(locale, 'Started At', 'وقت البدء'), value: <TimestampCell value={detailTarget.startedAt} locale={locale} /> },
              ]}
            />
            {detailTarget.mounts.length > 0 && (
              <div className="space-y-2">
                <h3 className="text-[15px] font-semibold text-text">{bi(locale, 'Mounts', 'نقاط الربط')}</h3>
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
                <span>{bi(locale, 'Recent Logs', 'السجلات الأخيرة')}</span>
              </h3>
              <pre dir="ltr" className="rounded-card border border-line bg-sunken p-3 text-[12px] leading-[18px] font-mono overflow-x-auto max-h-[260px]">
                {detailTarget.logs.length > 0 ? detailTarget.logs.join('\n') : bi(locale, 'No log lines returned.', 'لم يتم إرجاع أسطر سجل.')}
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
        title={stackLogsTarget ? `${stackLogsTarget.stack}` : bi(locale, 'Stack Logs', 'سجلات المكدس')}
        description={stackLogsTarget?.account}
      >
        {stackLogsTarget && (
          <pre dir="ltr" className="rounded-card border border-line bg-sunken p-3 text-[12px] leading-[18px] font-mono overflow-x-auto max-h-[420px]">
            {stackLogsTarget.lines.length > 0 ? stackLogsTarget.lines.join('\n') : bi(locale, 'No log lines returned.', 'لم يتم إرجاع أسطر سجل.')}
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
  const runOp = async (action: Record<string, unknown>, okTitle: string, revision?: string) => {
    if (!scopeData || !selectedAccount) return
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
    } catch (err) {
      const parsed = parseApiFailure(err, locale)
      pushToast({ tone: 'bad', title: bi(locale, 'Operation refused', 'تم رفض العملية'), description: parsed.message })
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
      pushToast({ tone: 'bad', title: bi(locale, 'Registry search failed', 'فشل البحث في السجل'), description: parsed.message })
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
      pushToast({ tone: 'ok', title: bi(locale, 'Container policy saved', 'تم حفظ سياسة الحاويات') })
    } catch (err) {
      const parsed = parseApiFailure(err, locale)
      pushToast({ tone: 'bad', title: bi(locale, 'Save refused', 'تم رفض الحفظ'), description: parsed.message })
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
      pushToast({ tone: 'ok', title: bi(locale, 'Catalog feed updated', 'تم تحديث دليل التطبيقات') })
    } catch (err) {
      const parsed = parseApiFailure(err, locale)
      pushToast({ tone: 'bad', title: bi(locale, 'Catalog import failed', 'فشل استيراد الدليل'), description: parsed.message })
    }
  }

  const accountSelector = (
    <div className="max-w-sm">
      <Field label={bi(locale, 'Workspace Account', 'حساب مساحة العمل')}>
        {({ id, describedBy, invalid }) => (
          <Select
            id={id}
            ariaDescribedBy={describedBy}
            invalid={invalid}
            value={selectedAccount}
            onValueChange={val => {
              setSelectedAccount(val)
            }}
            placeholder={bi(locale, 'Select an account', 'اختر حساباً')}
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
        subtitle={bi(
          locale,
          'Inspect host Podman and Docker runtime facts, rootless images, networks, volumes, and trust policy.',
          'فحص خصائص محركات Podman وDocker على الخادم، والصور والشبكات ووحدات التخزين وسياسة الثقة.',
        )}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state={capability} detail={containerReasonLabel(locale, engineData?.reason)} />}
        primaryAction={{
          label: bi(locale, 'Refresh', 'تحديث'),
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
              label: bi(locale, 'Host Runtimes', 'بيئات التشغيل'),
              content: (
                <div className="space-y-6">
                  {(engineData?.engines ?? []).map(eng => (
                    <Card key={eng.engine}>
                      <CardHeader
                        title={<span className="capitalize">{eng.engine}</span>}
                        subtitle={eng.version ?? containerReasonLabel(locale, eng.reason)}
                        actions={<ServiceStateBadge state={eng.state} locale={locale} />}
                      />
                      <CardBody className="space-y-4">
                        {eng.facts ? (
                          <FactGrid
                            columns={4}
                            items={[
                              { id: 'runtime', label: bi(locale, 'OCI Runtime', 'مشغل OCI'), value: eng.facts.runtime ?? '—', technical: true },
                              { id: 'storage', label: bi(locale, 'Storage Driver', 'سائق التخزين'), value: eng.facts.storageDriver ?? '—', technical: true },
                              { id: 'cgroup', label: bi(locale, 'cgroup Version', 'إصدار cgroup'), value: eng.facts.cgroupVersion ?? '—', technical: true },
                              {
                                id: 'rootless',
                                label: bi(locale, 'Rootless Support', 'دعم التشغيل المعزول'),
                                value: eng.facts.rootless === null ? '—' : eng.facts.rootless ? bi(locale, 'Yes', 'نعم') : bi(locale, 'No', 'لا'),
                              },
                              {
                                id: 'images',
                                label: bi(locale, 'Host Images', 'صور الخادم'),
                                value: formatNumber(eng.images.length, locale),
                              },
                              {
                                id: 'networks',
                                label: bi(locale, 'Host Networks', 'شبكات الخادم'),
                                value: formatNumber(eng.networks.length, locale),
                              },
                              {
                                id: 'volumes',
                                label: bi(locale, 'Host Volumes', 'وحدات التخزين'),
                                value: formatNumber(eng.volumes.length, locale),
                              },
                              {
                                id: 'registries',
                                label: bi(locale, 'Configured Registries', 'السجلات المهيأة'),
                                value: eng.facts.registries.join(', ') || '—',
                                technical: true,
                              },
                            ]}
                          />
                        ) : (
                          <EmptyState
                            title={biTpl(locale, '{engine} runtime facts unavailable', 'بيانات {engine} غير متوفرة', { engine: eng.engine })}
                            description={containerReasonLabel(locale, eng.reason)}
                          />
                        )}
                      </CardBody>
                    </Card>
                  ))}

                  {scopeData && (
                    <Card>
                      <CardHeader
                        title={bi(locale, 'Rootless Engine Maintenance', 'صيانة المحرك المعزول')}
                        actions={
                          <Button
                            size="sm"
                            variant="secondary"
                            disabled={!scopeData.actions.write}
                            onClick={() => void runOp({ op: 'engine.repair' }, bi(locale, 'Account engine repaired', 'تم إصلاح محرك الحساب'))}
                            leadingIcon={<Wrench className="size-4" aria-hidden="true" />}
                          >
                            {bi(locale, 'Repair Account Engine', 'إصلاح محرك الحساب')}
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
              label: bi(locale, 'Images & Registries', 'الصور والسجلات'),
              content: (
                <div className="space-y-6">
                  <Card>
                    <CardHeader
                      title={bi(locale, 'Account Container Images', 'صور حاويات الحساب')}
                      actions={
                        <div className="flex flex-wrap gap-2">
                          <Button
                            size="sm"
                            variant="secondary"
                            disabled={!scopeData?.actions.jobs}
                            onClick={() => openDialog(setPullOpen)}
                            leadingIcon={<Plus className="size-4" aria-hidden="true" />}
                          >
                            {bi(locale, 'Pull Image', 'سحب صورة')}
                          </Button>
                          <Button
                            size="sm"
                            variant="secondary"
                            disabled={!scopeData?.actions.write}
                            onClick={() => openDialog(setLoginOpen)}
                          >
                            {bi(locale, 'Registry Login', 'تسجيل دخول السجل')}
                          </Button>
                          <Button
                            size="sm"
                            variant="ghost"
                            disabled={!scopeData?.actions.write}
                            onClick={() => void runOp({ op: 'image.prune' }, bi(locale, 'Unused images pruned', 'تم تنظيف الصور غير المستخدمة'))}
                          >
                            {bi(locale, 'Prune Images', 'تنظيف الصور')}
                          </Button>
                        </div>
                      }
                    />
                    <CardBody className="space-y-4">
                      {accountSelector}
                      <div className="grid grid-cols-1 sm:grid-cols-3 gap-3 items-end">
                        <Field label={bi(locale, 'Registry', 'السجل')}>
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
                        <Field label={bi(locale, 'Search Term', 'عبارة البحث')}>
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
                            {bi(locale, 'Search Registry', 'بحث في السجل')}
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
                            { id: 'name', header: bi(locale, 'Image', 'الصورة'), mobileRole: 'primary', cell: r => <Tech>{r.name}</Tech> },
                            { id: 'desc', header: bi(locale, 'Description', 'الوصف'), cell: r => <span className="text-[13px] text-text-2">{r.description}</span> },
                            { id: 'stars', header: bi(locale, 'Stars', 'النجوم'), align: 'end', numeric: true, cell: r => formatNumber(r.stars, locale) },
                            {
                              id: 'pull',
                              header: bi(locale, 'Action', 'إجراء'),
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
                                  {bi(locale, 'Pull', 'سحب')}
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
                    emptyTitle={bi(locale, 'No images stored for this account', 'لا توجد صور محفوظة لهذا الحساب')}
                    columns={[
                      {
                        id: 'tags',
                        header: bi(locale, 'Tags', 'الوسوم'),
                        mobileRole: 'primary',
                        cell: r => (r.tags.length > 0 ? <Tech>{r.tags.join(', ')}</Tech> : <Tech>{r.id.slice(0, 12)}</Tech>),
                      },
                      {
                        id: 'id',
                        header: bi(locale, 'Digest', 'المعرف'),
                        cell: r => <Tech>{r.id.slice(0, 16)}</Tech>,
                      },
                      {
                        id: 'size',
                        header: bi(locale, 'Size', 'الحجم'),
                        align: 'end',
                        numeric: true,
                        cell: r => (r.size ? <Tech>{r.size}</Tech> : '—'),
                      },
                      {
                        id: 'actions',
                        header: bi(locale, 'Actions', 'إجراءات'),
                        align: 'end',
                        mobileRole: 'actions',
                        cell: r => (
                          <Button
                            size="sm"
                            variant="danger"
                            disabled={!scopeData?.actions.write}
                            onClick={() => void runOp({ op: 'image.remove', id: r.id }, bi(locale, 'Image removed', 'تمت إزالة الصورة'))}
                            leadingIcon={<Trash2 className="size-3.5" aria-hidden="true" />}
                          >
                            {bi(locale, 'Remove', 'إزالة')}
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
              label: bi(locale, 'Networks & Volumes', 'الشبكات ووحدات التخزين'),
              content: (
                <div className="space-y-6">
                  <Card>
                    <CardBody className="flex flex-wrap items-end justify-between gap-4">
                      {accountSelector}
                      <div className="flex flex-wrap gap-2">
                        <Button size="sm" variant="secondary" disabled={!scopeData?.actions.write} onClick={() => openDialog(setNetworkOpen)}>
                          {bi(locale, 'Create Network', 'إنشاء شبكة')}
                        </Button>
                        <Button
                          size="sm"
                          variant="ghost"
                          disabled={!scopeData?.actions.write}
                          onClick={() => void runOp({ op: 'network.prune' }, bi(locale, 'Unused networks pruned', 'تم تنظيف الشبكات غير المستخدمة'))}
                        >
                          {bi(locale, 'Prune Networks', 'تنظيف الشبكات')}
                        </Button>
                        <Button size="sm" variant="secondary" disabled={!scopeData?.actions.write} onClick={() => openDialog(setVolumeOpen)}>
                          {bi(locale, 'Create Volume', 'إنشاء وحدة تخزين')}
                        </Button>
                        <Button
                          size="sm"
                          variant="ghost"
                          disabled={!scopeData?.actions.write}
                          onClick={() => void runOp({ op: 'volume.prune' }, bi(locale, 'Unused volumes pruned', 'تم تنظيف وحدات التخزين غير المستخدمة'))}
                        >
                          {bi(locale, 'Prune Volumes', 'تنظيف وحدات التخزين')}
                        </Button>
                      </div>
                    </CardBody>
                  </Card>

                  <DataTable
                    rows={scopeData?.networks ?? []}
                    getRowId={n => n.name}
                    getRowLabel={n => n.name}
                    emptyTitle={bi(locale, 'No custom account networks', 'لا توجد شبكات مخصصة للحساب')}
                    columns={[
                      { id: 'name', header: bi(locale, 'Network', 'الشبكة'), mobileRole: 'primary', cell: n => <Tech>{n.name}</Tech> },
                      { id: 'driver', header: bi(locale, 'Driver', 'السائق'), cell: n => n.driver ?? '—' },
                      { id: 'subnets', header: bi(locale, 'Subnets', 'الشبكات الفرعية'), cell: n => <Tech>{n.subnets.join(', ') || '—'}</Tech> },
                      {
                        id: 'actions',
                        header: bi(locale, 'Actions', 'إجراءات'),
                        align: 'end',
                        cell: n => (
                          <Button
                            size="sm"
                            variant="danger"
                            disabled={!scopeData?.actions.write}
                            onClick={() => void runOp({ op: 'network.remove', name: n.name }, bi(locale, 'Network removed', 'تمت إزالة الشبكة'))}
                          >
                            {bi(locale, 'Remove', 'إزالة')}
                          </Button>
                        ),
                      },
                    ]}
                  />

                  <DataTable
                    rows={scopeData?.volumes ?? []}
                    getRowId={v => v.name}
                    getRowLabel={v => v.name}
                    emptyTitle={bi(locale, 'No volumes in this account', 'لا توجد وحدات تخزين في هذا الحساب')}
                    columns={[
                      { id: 'name', header: bi(locale, 'Volume', 'وحدة التخزين'), mobileRole: 'primary', cell: v => <Tech>{v.name}</Tech> },
                      { id: 'driver', header: bi(locale, 'Driver', 'السائق'), cell: v => <Tech>{v.driver}</Tech> },
                      {
                        id: 'actions',
                        header: bi(locale, 'Actions', 'إجراءات'),
                        align: 'end',
                        cell: v => (
                          <Button
                            size="sm"
                            variant="danger"
                            disabled={!scopeData?.actions.write}
                            onClick={() => void runOp({ op: 'volume.remove', name: v.name }, bi(locale, 'Volume removed', 'تمت إزالة وحدة التخزين'))}
                          >
                            {bi(locale, 'Remove', 'إزالة')}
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
              label: bi(locale, 'Policy & Catalog', 'السياسة والدليل'),
              content: policyData ? (
                <div className="space-y-6">
                  <Card>
                    <CardHeader
                      title={bi(locale, 'Container Trust Policy & Signed Catalog', 'سياسة الثقة والدليل الموقع')}
                      actions={
                        <div className="flex flex-wrap gap-2">
                          <Button size="sm" variant="secondary" disabled={!policyData?.actions.importCatalog} onClick={() => setCatalogEnvelopeOpen(true)}>
                            {bi(locale, 'Import Signed Catalog', 'استيراد دليل موقع')}
                          </Button>
                          <Button size="sm" variant="primary" loading={savingPolicy} disabled={!policyData?.actions.save} onClick={() => void handleSavePolicy()}>
                            {bi(locale, 'Save Policy', 'حفظ السياسة')}
                          </Button>
                        </div>
                      }
                    />
                    <CardBody className="space-y-4">
                      <LiveFormNotice form={policyForm} />
                      {!policyData.actions.save && (
                        <p role="note" className="text-sm text-muted">
                          {bi(
                            locale,
                            'This server reads containers but cannot change them, so the trust policy and catalog are shown only.',
                            'يقرأ هذا الخادم الحاويات ولا يستطيع تغييرها، لذا تُعرض سياسة الثقة والدليل للاطلاع فقط.',
                          )}
                        </p>
                      )}
                      <FactGrid
                        columns={3}
                        items={[
                          { id: 'src', label: bi(locale, 'Catalog Source', 'مصدر الدليل'), value: stateLabel(locale, policyData.catalog.source) },
                          {
                            id: 'seq',
                            label: bi(locale, 'Sequence', 'التسلسل'),
                            value: policyData.catalog.sequence !== null ? formatNumber(policyData.catalog.sequence, locale) : '—',
                          },
                          { id: 'exp', label: bi(locale, 'Expires At', 'تاريخ الانتهاء'), value: <TimestampCell value={policyData.catalog.expiresAt} locale={locale} /> },
                          { id: 'cfg', label: bi(locale, 'Policy Path', 'مسار السياسة'), value: policyData.configPath, technical: true },
                          { id: 'stk', label: bi(locale, 'Stack Root', 'مسار المكدسات'), value: policyData.stackPath, technical: true },
                        ]}
                      />
                      <div className="max-w-lg">
                        <Field label={bi(locale, 'Signed Catalog Feed URL', 'رابط تغذية الدليل الموقع')}>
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
                    emptyTitle={bi(locale, 'No trusted registries configured', 'لم يتم تكوين سجلات موثوقة')}
                    columns={[
                      { id: 'host', header: bi(locale, 'Registry Host', 'مضيف السجل'), mobileRole: 'primary', cell: r => <Tech>{r.host}</Tech> },
                      { id: 'ns', header: bi(locale, 'Namespace', 'نطاق الأسماء'), cell: r => r.namespace ? <Tech>{r.namespace}</Tech> : '—' },
                      { id: 'mirror', header: bi(locale, 'Mirror', 'المرآة'), cell: r => r.mirror ? <Tech>{r.mirror}</Tech> : '—' },
                    ]}
                  />
                </div>
              ) : (
                <EmptyState title={bi(locale, 'Policy data unavailable', 'بيانات السياسة غير متاحة')} />
              ),
            },
          ]}
        />
      )}

      <Dialog
        open={pullOpen}
        onOpenChange={setPullOpen}
        title={bi(locale, 'Pull Container Image', 'سحب صورة حاوية')}
        footer={
          <div className="flex justify-end gap-2">
            <Button variant="ghost" onClick={() => setPullOpen(false)}>{bi(locale, 'Cancel', 'إلغاء')}</Button>
            <Button
              variant="primary"
              disabled={!pullImageRef.trim()}
              onClick={async () => {
                await runOp({ op: 'image.pull', image: pullImageRef.trim() }, bi(locale, 'Image pull queued', 'تمت جدولة سحب الصورة'), dialogRevision)
                setPullOpen(false)
                setPullImageRef('')
              }}
            >
              {bi(locale, 'Pull', 'سحب')}
            </Button>
          </div>
        }
      >
        <Field label={bi(locale, 'Image Reference', 'مرجع الصورة')} required>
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
        title={bi(locale, 'Registry Login', 'تسجيل دخول السجل')}
        footer={
          <div className="flex justify-end gap-2">
            <Button variant="ghost" onClick={() => setLoginOpen(false)}>{bi(locale, 'Cancel', 'إلغاء')}</Button>
            <Button
              variant="primary"
              disabled={!loginHost.trim() || !loginUser.trim() || !loginPassword}
              onClick={async () => {
                await runOp(
                  { op: 'registry.login', host: loginHost.trim(), username: loginUser.trim(), password: loginPassword },
                  bi(locale, 'Registry credentials stored', 'تم حفظ بيانات دخول السجل'),
                  dialogRevision,
                )
                setLoginPassword('')
                setLoginOpen(false)
              }}
            >
              {bi(locale, 'Sign in', 'دخول')}
            </Button>
          </div>
        }
      >
        <div className="space-y-4">
          <Field label={bi(locale, 'Registry Host', 'مضيف السجل')} required>
            {({ id, describedBy }) => <Input id={id} aria-describedby={describedBy} technicalLtr value={loginHost} onChange={e => setLoginHost(e.target.value)} placeholder="ghcr.io" />}
          </Field>
          <Field label={bi(locale, 'Username', 'اسم المستخدم')} required>
            {({ id, describedBy }) => <Input id={id} aria-describedby={describedBy} technicalLtr value={loginUser} onChange={e => setLoginUser(e.target.value)} />}
          </Field>
          <Field label={bi(locale, 'Password / Token', 'كلمة المرور أو الرمز')} required>
            {({ id, describedBy }) => <Input id={id} aria-describedby={describedBy} type="password" allowPasswordToggle value={loginPassword} onChange={e => setLoginPassword(e.target.value)} />}
          </Field>
        </div>
      </Dialog>

      <Dialog
        open={networkOpen}
        onOpenChange={setNetworkOpen}
        title={bi(locale, 'Create Account Network', 'إنشاء شبكة للحساب')}
        footer={
          <div className="flex justify-end gap-2">
            <Button variant="ghost" onClick={() => setNetworkOpen(false)}>{bi(locale, 'Cancel', 'إلغاء')}</Button>
            <Button
              variant="primary"
              disabled={!networkName.trim()}
              onClick={async () => {
                await runOp(
                  {
                    op: 'network.create',
                    name: networkName.trim(),
                    subnet: networkSubnet.trim() ? networkSubnet.trim() : null,
                    gateway: null,
                    range: null,
                    ipv6Subnet: null,
                    labels: [],
                  },
                  bi(locale, 'Network created', 'تم إنشاء الشبكة'),
                  dialogRevision,
                )
                setNetworkOpen(false)
                setNetworkName('')
                setNetworkSubnet('')
              }}
            >
              {bi(locale, 'Create', 'إنشاء')}
            </Button>
          </div>
        }
      >
        <div className="space-y-4">
          <Field label={bi(locale, 'Network Name', 'اسم الشبكة')} required>
            {({ id, describedBy }) => <Input id={id} aria-describedby={describedBy} technicalLtr value={networkName} onChange={e => setNetworkName(e.target.value)} placeholder="app-net" />}
          </Field>
          <Field label={bi(locale, 'Subnet (CIDR, optional)', 'الشبكة الفرعية (CIDR اختياري)')}>
            {({ id, describedBy }) => <Input id={id} aria-describedby={describedBy} technicalLtr value={networkSubnet} onChange={e => setNetworkSubnet(e.target.value)} placeholder="10.89.10.0/24" />}
          </Field>
        </div>
      </Dialog>

      <Dialog
        open={volumeOpen}
        onOpenChange={setVolumeOpen}
        title={bi(locale, 'Create Account Volume', 'إنشاء وحدة تخزين للحساب')}
        footer={
          <div className="flex justify-end gap-2">
            <Button variant="ghost" onClick={() => setVolumeOpen(false)}>{bi(locale, 'Cancel', 'إلغاء')}</Button>
            <Button
              variant="primary"
              disabled={!volumeName.trim()}
              onClick={async () => {
                await runOp(
                  { op: 'volume.create', name: volumeName.trim(), options: [], labels: [] },
                  bi(locale, 'Volume created', 'تم إنشاء وحدة التخزين'),
                  dialogRevision,
                )
                setVolumeOpen(false)
                setVolumeName('')
              }}
            >
              {bi(locale, 'Create', 'إنشاء')}
            </Button>
          </div>
        }
      >
        <Field label={bi(locale, 'Volume Name', 'اسم وحدة التخزين')} required>
          {({ id, describedBy }) => <Input id={id} aria-describedby={describedBy} technicalLtr value={volumeName} onChange={e => setVolumeName(e.target.value)} placeholder="app-data" />}
        </Field>
      </Dialog>

      <Dialog
        open={catalogEnvelopeOpen}
        onOpenChange={setCatalogEnvelopeOpen}
        title={bi(locale, 'Import Signed Catalog', 'استيراد دليل موقع')}
        footer={
          <div className="flex justify-end gap-2">
            <Button variant="ghost" onClick={() => setCatalogEnvelopeOpen(false)}>{bi(locale, 'Cancel', 'إلغاء')}</Button>
            <Button
              variant="primary"
              disabled={!policyData?.actions.importCatalog || (!catalogUrlInput.trim() && !catalogEnvelopeInput.trim())}
              onClick={() => void handleImportCatalog()}
            >
              {bi(locale, 'Import', 'استيراد')}
            </Button>
          </div>
        }
      >
        <div className="space-y-4">
          <Field label={bi(locale, 'Feed URL', 'رابط التغذية')}>
            {({ id, describedBy }) => <Input id={id} aria-describedby={describedBy} technicalLtr value={catalogUrlInput} onChange={e => setCatalogUrlInput(e.target.value)} placeholder="https://..." />}
          </Field>
          <Field label={bi(locale, 'Signed Envelope JSON (optional)', 'غلاف JSON الموقع (اختياري)')}>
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
