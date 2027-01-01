import { ArrowUpRight, CopyPlus, ExternalLink, RefreshCw, Trash2 } from 'lucide-react'
import { useMemo, useState } from 'react'
import {
  ActionMenu,
  Bdi,
  Button,
  ConfirmDialog,
  DataTable,
  DateCell,
  Dialog,
  Drawer,
  ErrorState,
  Field,
  Form,
  Input,
  LiveReadState,
  OptionCards,
  PageHeader,
  Select,
  StatusBadge,
  Switch,
  TableSkeleton,
  useToast,
  type DataTableColumn,
  type RowAction,
} from '../../../components/index.ts'
import { JobProgress, RunningJobs } from '../../../components/ProgressMeter.tsx'
import { apiDelete, apiGet, apiPost } from '../../../lib/api-client.ts'
import { formatBytes, formatDateTime } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { useJobRun, type JobStarted, type JobStatus } from '../../../lib/jobs.ts'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { parseApiError, useDomainHeader } from './shared.tsx'
import type {
  DomainWorkspaceResponse,
  SiteCopiesResponse,
  SiteCopy,
  SiteCopyLook,
  WorkspacePageProps,
} from './types.ts'
import './messages.ts'

/** What a copy that succeeded has to say. */
interface CopyDone {
  readonly cutValues?: readonly string[]
}

interface CopyRow extends SiteCopy {
  readonly name: string
  readonly liveName: string
}

type Task = 'push' | 'refresh' | 'delete'

const isRunning = (status: JobStatus | null) => status === 'queued' || status === 'running'

export function StagingPage(props: WorkspacePageProps) {
  const { page } = props
  const { locale, t } = useI18n()
  const { pageTitle, breadcrumbs } = useDomainHeader(props)
  const { pushToast } = useToast()
  const { data: view, loading, error, reload } = useLiveResource(
    signal => apiGet<SiteCopiesResponse>('/api/account/site-copies', { signal }),
    { topics: ['state', 'job'] },
  )
  const run = useJobRun()
  const [creating, setCreating] = useState(false)
  const [task, setTask] = useState<{ readonly of: Task; readonly row: CopyRow } | null>(null)

  const rows = useMemo<readonly CopyRow[]>(() => {
    const names = new Map(view?.sites.map(site => [site.id, site.name]))
    return (view?.copies ?? []).map(copy => ({
      ...copy,
      name: names.get(copy.targetId) ?? copy.targetId,
      liveName: names.get(copy.sourceId) ?? copy.sourceId,
    }))
  }, [view])

  const messageOf = (err: unknown) => parseApiError(err, t('xpanelDomains.common.saveFailed')).message

  /** Resolves once the server took the job; how it ends shows in its meter and a message. */
  const start = async (request: Promise<JobStarted>, done: string) => {
    await request
    void run.follow<CopyDone>(request)
      .then(
        ({ cutValues }) => pushToast(cutValues?.length
          ? { title: t('xpanelDomains.staging.cut', { count: cutValues.length }), description: cutValues.join('\n'), tone: 'warn' }
          : { title: done, tone: 'ok' }),
        (err: unknown) => pushToast({ title: messageOf(err), tone: 'bad' }),
      )
      .finally(() => void reload())
    await reload()
  }

  const columns = useMemo<DataTableColumn<CopyRow>[]>(() => [
    {
      id: 'name',
      header: t('xpanelDomains.common.domain'),
      sortValue: row => row.name,
      mobileRole: 'primary',
      cell: row => (
        <div className="grid gap-1">
          <Bdi className="font-semibold text-text">{row.name}</Bdi>
          <span className="text-[13px] leading-(--ds-lh-13) text-muted">{t('xpanelDomains.staging.copyOf', { name: row.liveName })}</span>
        </div>
      ),
    },
    {
      id: 'state',
      header: t('xpanelDomains.common.status'),
      sortValue: row => row.jobStatus ?? '',
      mobileRole: 'secondary',
      cell: row => isRunning(row.jobStatus) ? <StatusBadge tone="info" label={t('xpanelDomains.staging.state.running')} />
        : row.jobStatus === 'failed' ? <StatusBadge tone="bad" label={t('xpanelDomains.staging.state.failed')} />
          : row.jobStatus === 'cancelled' ? <StatusBadge tone="warn" label={t('xpanelDomains.staging.state.unknown')} />
            : <StatusBadge tone="ok" label={t('xpanelDomains.staging.state.succeeded')} />,
    },
    {
      id: 'createdAt',
      header: t('xpanelDomains.common.createdAt'),
      sortValue: row => row.createdAt,
      cell: row => <DateCell>{formatDateTime(row.createdAt, locale)}</DateCell>,
    },
    {
      id: 'pushedAt',
      header: t('xpanelDomains.staging.pushedAt'),
      sortValue: row => row.pushedAt ?? '',
      cell: row => row.pushedAt ? <DateCell>{formatDateTime(row.pushedAt, locale)}</DateCell> : '—',
    },
  ], [t, locale])

  const rowActions = useMemo<readonly RowAction<CopyRow>[]>(() => [
    {
      id: 'push',
      action: row => (
        <Button variant="secondary" size="sm" leadingIcon={<ArrowUpRight className="size-3.5" />}
          disabled={isRunning(row.jobStatus)} onClick={() => setTask({ of: 'push', row })}>
          {t('xpanelDomains.staging.push')}
        </Button>
      ),
    },
    {
      id: 'more',
      action: row => (
        <ActionMenu
          items={[
            {
              id: 'open',
              label: t('xpanelDomains.staging.open'),
              icon: <ExternalLink className="size-4" />,
              onSelect: () => { window.open(`http://${row.name}/`, '_blank', 'noopener') },
            },
            {
              id: 'refresh',
              label: t('xpanelDomains.staging.refresh'),
              icon: <RefreshCw className="size-4" />,
              disabled: isRunning(row.jobStatus),
              onSelect: () => setTask({ of: 'refresh', row }),
            },
            {
              id: 'delete',
              label: t('xpanelDomains.staging.delete'),
              icon: <Trash2 className="size-4" />,
              destructive: true,
              disabled: isRunning(row.jobStatus),
              onSelect: () => setTask({ of: 'delete', row }),
            },
          ]}
        />
      ),
    },
  ], [t])

  const remove = async (row: CopyRow) => {
    const done = await apiDelete<{ readonly keptFolders: readonly string[] }>(`/api/account/site-copies/${row.targetId}`)
    pushToast(done.keptFolders.length === 0
      ? { title: t('xpanelDomains.staging.deleted'), description: row.name, tone: 'ok' }
      : { title: t('xpanelDomains.staging.filesKept'), description: done.keptFolders.join('\n'), tone: 'warn' })
    await reload()
  }

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state={page.disposition ?? 'verified'} />}
        primaryAction={{
          label: t('xpanelDomains.staging.create'),
          icon: <CopyPlus className="size-4" />,
          disabled: !view?.sites.length,
          onClick: () => setCreating(true),
        }}
      />

      {run.job && <JobProgress job={run.job} />}
      <RunningJobs kindPrefix="application.site-copy" except={run.job?.id} />
      <RunningJobs kindPrefix="restore.site-copy" except={run.job?.id} />

      {error && <ErrorState message={messageOf(error)} onRetry={() => void reload()} />}
      {loading && !view ? <TableSkeleton rows={3} columns={4} /> : view && (
        <DataTable
          rows={rows}
          columns={columns}
          rowActions={rowActions}
          getRowId={row => row.targetId}
          getRowLabel={row => row.name}
          searchable={rows.length > 10}
          searchPlaceholder={t('xpanelDomains.staging.search')}
          searchMatcher={(row, q) => `${row.name} ${row.liveName}`.toLowerCase().includes(q)}
          emptyTitle={t('xpanelDomains.staging.empty')}
          emptyDescription={t('xpanelDomains.staging.emptyDesc')}
        />
      )}

      {view && (
        <Drawer
          open={creating}
          onOpenChange={setCreating}
          title={t('xpanelDomains.staging.create')}
          description={t('xpanelDomains.staging.formDesc')}
        >
          <NewCopy
            view={view}
            onStart={async (request) => {
              await start(request, t('xpanelDomains.staging.done'))
              setCreating(false)
            }}
            onSiteMade={() => void reload()}
          />
        </Drawer>
      )}

      {task?.of === 'push' && (
        <PushDialog
          key={task.row.targetId}
          row={task.row}
          onClose={() => setTask(null)}
          onStart={request => start(request, t('xpanelDomains.staging.pushDone'))}
        />
      )}
      <ConfirmDialog
        reversible={false}
        open={task?.of === 'refresh'}
        onOpenChange={(open) => { if (!open) setTask(null) }}
        title={t('xpanelDomains.staging.refreshTitle')}
        description={t('xpanelDomains.staging.refreshDesc')}
        targetLabel={task?.row.name ?? ''}
        confirmLabel={t('xpanelDomains.staging.refresh')}
        destructive
        onConfirm={async () => {
          if (task) await start(apiPost<JobStarted>(`/api/account/site-copies/${task.row.targetId}/refresh`, {}), t('xpanelDomains.staging.done'))
        }}
      />
      <ConfirmDialog
        reversible
        open={task?.of === 'delete'}
        onOpenChange={(open) => { if (!open) setTask(null) }}
        title={t('xpanelDomains.staging.deleteTitle')}
        description={t('xpanelDomains.staging.deleteDesc')}
        targetLabel={task?.row.name ?? ''}
        confirmLabel={t('xpanelDomains.staging.delete')}
        destructive
        onConfirm={async () => { if (task) await remove(task.row) }}
      />
    </div>
  )
}

interface PushDialogProps {
  readonly row: CopyRow
  readonly onClose: () => void
  readonly onStart: (request: Promise<JobStarted>) => Promise<void>
}

function PushDialog({ row, onClose, onStart }: PushDialogProps) {
  const { t } = useI18n()
  const [databases, setDatabases] = useState(false)
  const [clean, setClean] = useState(false)
  const [busy, setBusy] = useState(false)
  const [failure, setFailure] = useState<string | null>(null)

  const push = async () => {
    setBusy(true)
    setFailure(null)
    try {
      await onStart(apiPost<JobStarted>(`/api/account/site-copies/${row.targetId}/push`, { databases, removeOtherFiles: clean }))
      onClose()
    } catch (err) {
      setFailure(parseApiError(err, t('xpanelDomains.common.saveFailed')).message)
    } finally {
      setBusy(false)
    }
  }

  return (
    <Dialog
      open
      busy={busy}
      onOpenChange={(open) => { if (!open) onClose() }}
      title={t('xpanelDomains.staging.pushTitle', { name: row.liveName })}
      description={t('xpanelDomains.staging.pushDesc')}
      footer={
        <>
          <Button variant="secondary" disabled={busy} onClick={onClose}>{t('common.cancel')}</Button>
          <Button variant="danger" loading={busy} disabled={busy} onClick={() => void push()}>{t('xpanelDomains.staging.push')}</Button>
        </>
      }
    >
      <div className="grid gap-4">
        {failure && <ErrorState message={failure} />}
        {row.databases.length > 0 && (
          <Switch label={t('xpanelDomains.staging.pushDatabases')} description={t('xpanelDomains.staging.pushDatabasesNote')}
            checked={databases} onCheckedChange={setDatabases} disabled={busy} />
        )}
        <Switch label={t('xpanelDomains.staging.pushClean')} description={t('xpanelDomains.staging.pushCleanNote')}
          checked={clean} onCheckedChange={setClean} disabled={busy} />
      </div>
    </Dialog>
  )
}

interface NewCopyProps {
  readonly view: SiteCopiesResponse
  readonly onStart: (request: Promise<JobStarted>) => Promise<void>
  /** A subdomain was made for the copy, whether or not the copy starts. */
  readonly onSiteMade: () => void
}

function NewCopy({ view, onStart, onSiteMade }: NewCopyProps) {
  const { locale, t } = useI18n()
  const [sourceId, setSourceId] = useState((view.sites.find(site => site.kind === 'primary') ?? view.sites[0])?.id ?? '')
  const [purpose, setPurpose] = useState<'staging' | 'separate'>('staging')
  const [place, setPlace] = useState<'new' | 'existing'>('new')
  const [label, setLabel] = useState('staging')
  const [dns, setDns] = useState(true)
  const [targetId, setTargetId] = useState('')
  const [busy, setBusy] = useState(false)
  const [failure, setFailure] = useState<{ readonly message: string; readonly made?: string } | null>(null)

  const { data: look, error } = useLiveResource(
    signal => apiGet<SiteCopyLook>(`/api/account/site-copies/${sourceId}`, { signal }),
    { topics: [], deps: [sourceId] },
  )
  const found = look?.domainId === sourceId ? look : null
  const source = view.sites.find(site => site.id === sourceId)
  const others = view.sites.filter(site => site.id !== sourceId)
  const size = (bytes: number | null) => bytes === null ? '—' : formatBytes(bytes, locale)

  const refused = found?.databases.some(database => database.engine !== 'mariadb') ? t('xpanelDomains.staging.postgresql')
    : found && found.bytes !== null && found.remainingBytes !== null && found.bytes > found.remainingBytes ? t('xpanelDomains.staging.tooLarge')
      : null
  const ready = found && !refused && (place === 'new' ? label.trim() : targetId)

  const submit = async () => {
    if (!source || !ready) return
    setBusy(true)
    setFailure(null)
    let made: string | undefined
    try {
      let target = targetId
      if (place === 'new') {
        const name = `${label.trim().toLowerCase()}.${source.name}`
        const { revision } = await apiGet<DomainWorkspaceResponse>('/api/domains')
        const after = await apiPost<DomainWorkspaceResponse>('/api/domains', {
          name, kind: 'subdomain', parentId: source.id, expectedRevision: revision, ...(dns && { autoDns: true }),
        })
        target = after.domains.find(domain => domain.name === name)?.id ?? ''
        made = name
        onSiteMade()
        setTargetId(target)
        setPlace('existing')
      }
      await onStart(apiPost<JobStarted>('/api/account/site-copies', { sourceId, targetId: target, staging: purpose === 'staging' }))
    } catch (err) {
      setFailure({ message: parseApiError(err, t('xpanelDomains.common.saveFailed')).message, made })
    } finally {
      setBusy(false)
    }
  }

  return (
    <Form className="ds-form" aria-label={t('xpanelDomains.staging.create')} onSubmit={() => void submit()}>
      {failure && <ErrorState message={failure.message} />}
      {failure?.made && <p className="text-[14px] leading-(--ds-lh-14) text-text-2">{t('xpanelDomains.staging.madeOnly', { name: failure.made })}</p>}
      <Field label={t('xpanelDomains.staging.source')} required>
        {({ id }) => (
          <Select id={id} value={sourceId} disabled={busy}
            onValueChange={(next) => { setSourceId(next); setTargetId('') }}
            options={view.sites.map(site => ({ value: site.id, label: site.name, technical: true }))} />
        )}
      </Field>

      {error ? <ErrorState message={parseApiError(error, t('xpanelDomains.common.saveFailed')).message} />
        : !found ? <p role="status" className="text-[14px] leading-(--ds-lh-14) text-muted">{t('xpanelDomains.staging.measuring')}</p> : (
          <dl className="grid grid-cols-2 gap-4 rounded-card border border-line bg-subtle p-4 text-[14px] leading-(--ds-lh-14)">
            <div className="grid content-start gap-2">
              <dt className="text-[13px] leading-(--ds-lh-13) text-muted">{t('xpanelDomains.staging.size')}</dt>
              <dd className="font-semibold text-text tabular-nums">{size(found.bytes)}</dd>
            </div>
            <div className="grid content-start gap-2">
              <dt className="text-[13px] leading-(--ds-lh-13) text-muted">{t('xpanelDomains.staging.remaining')}</dt>
              <dd className="font-semibold text-text tabular-nums">{size(found.remainingBytes)}</dd>
            </div>
            <div className="grid min-w-0 content-start gap-2">
              <dt className="text-[13px] leading-(--ds-lh-13) text-muted">{t('xpanelDomains.staging.databases')}</dt>
              <dd className="grid gap-1 wrap-anywhere text-text">
                {found.databases.length === 0 ? t('xpanelDomains.staging.none')
                  : found.databases.map(database => <Bdi key={database.name} className="font-mono text-[13px]">{database.name}</Bdi>)}
              </dd>
            </div>
            {found.dataFolders.length > 0 && (
              <div className="grid min-w-0 content-start gap-2">
                <dt className="text-[13px] leading-(--ds-lh-13) text-muted">{t('xpanelDomains.staging.folders')}</dt>
                <dd className="grid gap-1 wrap-anywhere text-text">
                  {found.dataFolders.map(folder => <Bdi key={folder} className="font-mono text-[13px]">{folder}</Bdi>)}
                </dd>
              </div>
            )}
          </dl>
        )}
      {refused && <ErrorState tone="warn" message={refused} />}

      <OptionCards legend={t('xpanelDomains.staging.purpose')} value={purpose} onChange={setPurpose} disabled={busy} options={[
        { value: 'staging', title: t('xpanelDomains.staging.staging'), note: t('xpanelDomains.staging.stagingNote') },
        { value: 'separate', title: t('xpanelDomains.staging.separate'), note: t('xpanelDomains.staging.separateNote') },
      ]} />
      <OptionCards legend={t('xpanelDomains.staging.target')} value={place} onChange={setPlace} disabled={busy} inRow options={[
        { value: 'new', title: t('xpanelDomains.staging.newSite') },
        { value: 'existing', title: t('xpanelDomains.staging.existingSite'), disabled: others.length === 0 },
      ]} />
      {place === 'new' ? (
        <>
          <Field label={t('xpanelDomains.staging.subdomain')} required hint={t('xpanelDomains.staging.subdomainHint')}>
            {({ id, describedBy }) => (
              <div dir="ltr" className="flex flex-wrap items-center gap-2">
                <div className="min-w-32 grow basis-32">
                  <Input id={id} aria-describedby={describedBy} technicalLtr autoCapitalize="none" autoCorrect="off" spellCheck={false}
                    maxLength={63} value={label} disabled={busy} onChange={e => setLabel(e.target.value)} />
                </div>
                <Bdi className="font-mono text-[14px] text-text-2 wrap-anywhere">.{source?.name}</Bdi>
              </div>
            )}
          </Field>
          <Switch label={t('xpanelDomains.staging.dns')} description={t('xpanelDomains.staging.dnsNote')} checked={dns} onCheckedChange={setDns} disabled={busy} />
        </>
      ) : (
        <Field label={t('xpanelDomains.staging.existingSite')} required>
          {({ id }) => (
            <Select id={id} value={targetId} onValueChange={setTargetId} disabled={busy} placeholder={t('xpanelDomains.staging.chooseTarget')}
              options={others.map(site => ({ value: site.id, label: site.name, technical: true }))} />
          )}
        </Field>
      )}
      <div>
        <Button type="submit" variant="primary" leadingIcon={<CopyPlus className="size-4" />} loading={busy} disabled={busy || !ready}>
          {t('xpanelDomains.staging.start')}
        </Button>
      </div>
    </Form>
  )
}
