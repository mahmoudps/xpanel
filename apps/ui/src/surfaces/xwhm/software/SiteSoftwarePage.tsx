import { ArrowUpCircle, ExternalLink, FileUp, Plus, RefreshCw, Trash2 } from 'lucide-react'
import { useMemo, useState } from 'react'
import {
  ActionMenu,
  Bdi,
  Button,
  Card,
  CardBody,
  CardHeader,
  Combobox,
  ConfirmDialog,
  DataTable,
  Field,
  LiveReadState,
  PageHeader,
  Select,
  Switch,
  TableSkeleton,
  Tabs,
  useToast,
  type DataTableColumn,
  type RowAction,
} from '../../../components/index.ts'
import { JobProgress, RunningJobs } from '../../../components/ProgressMeter.tsx'
import { apiGet, apiPost, apiPut } from '../../../lib/api-client.ts'
import { formatMib } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { useJobRun } from '../../../lib/jobs.ts'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { reasonLabel } from '../../../lib/state-labels.ts'
import {
  InstallApplicationDialog,
  type AccountApplications,
  type ContainerApplicationOffer,
  type InstallRequest,
  type SiteApplicationOffer,
} from '../../Applications.tsx'
import { FormDialog } from '../../FormDialog.tsx'
import {
  ApiErrorBanner,
  FactGrid,
  parseActionFailure,
  parseApiFailure,
  Tech,
  TimestampCell,
  useWhmPageMeta,
  type ParsedApiFailure,
  type WorkspacePageProps,
} from './shared.tsx'

type Offer = SiteApplicationOffer | ContainerApplicationOffer

interface InstalledRow {
  readonly id: string
  readonly application: string
  readonly username: string
  readonly address: string | null
  readonly createdAt: string
}

interface ServerApplications {
  readonly state: 'read' | 'unavailable'
  /** Why the last check brought no newer index. */
  readonly reason: string | null
  readonly checkedAt: string | null
  readonly sequence: number | null
  readonly issuedAt: string | null
  readonly keyId: string | null
  /** How many descriptions this version of the panel cannot run. */
  readonly leftOut: number
  readonly applications: readonly Offer[]
  readonly installed: readonly InstalledRow[]
  readonly withheld: readonly string[]
  readonly revision: string
}

interface Started {
  readonly job: { readonly id: string }
}

type Change = InstallRequest | { readonly action: 'update' | 'remove'; readonly id: string }

const URL = '/api/server/applications'

/** The signed index of applications: what it holds, what the accounts can install, and where they did. */
export function SiteSoftwarePage(props: WorkspacePageProps) {
  const { locale, t, pageTitle, breadcrumbs } = useWhmPageMeta(props)
  const { pushToast } = useToast()
  const { data: view, loading, error: readError, reload } = useLiveResource(
    signal => apiGet<ServerApplications>(URL, { signal }), { topics: ['state', 'job'] },
  )
  const run = useJobRun()
  const [busy, setBusy] = useState(false)
  const [failure, setFailure] = useState<ParsedApiFailure | null>(null)
  const [importing, setImporting] = useState(false)
  const [choosing, setChoosing] = useState(false)
  const [installing, setInstalling] = useState<{ readonly username: string; readonly app: SiteApplicationOffer; readonly view: AccountApplications } | null>(null)
  const [removing, setRemoving] = useState<InstalledRow | null>(null)

  const act = async (work: () => Promise<unknown>) => {
    setBusy(true)
    setFailure(null)
    try {
      await work()
    } catch (err) {
      setFailure(parseActionFailure(err, locale))
    } finally {
      await reload()
      setBusy(false)
    }
  }

  const check = () => act(async () => {
    const now = await apiPost<ServerApplications>(`${URL}/check`, {})
    pushToast(now.reason
      ? { title: reasonLabel(locale, now.reason)!, tone: 'bad' }
      : { title: t('applications.server.checked'), tone: 'ok' })
  })

  const offer = (id: string, offered: boolean) => act(async () => {
    if (!view) return
    const withheld = offered ? view.withheld.filter(one => one !== id) : [...view.withheld, id]
    await apiPut<ServerApplications>(URL, { withheld, expectedRevision: view.revision })
  })

  const start = async (username: string, change: Change, done: string) => {
    const started = await apiPost<Started>(`${URL}/accounts/${encodeURIComponent(username)}`, change)
    void run.follow(Promise.resolve(started))
      .then(() => pushToast({ title: done, tone: 'ok' }), () => {})
      .finally(() => void reload())
    await reload()
  }

  const nameOf = (id: string) => view?.applications.find(app => app.id === id)?.name ?? id

  const offerColumns: readonly DataTableColumn<Offer>[] = [
    {
      id: 'name', header: t('applications.application'), sortValue: row => row.name.toLowerCase(), mobileRole: 'primary',
      cell: row => (
        <div className="grid gap-1">
          <bdi className="font-semibold text-text">{row.name}</bdi>
          <span className="text-[13px] leading-(--ds-lh-13) text-muted">{t(`applications.category.${row.category}`)}</span>
        </div>
      ),
    },
    {
      id: 'kind', header: t('applications.server.kind'), sortValue: row => row.kind, phone: 'under',
      cell: row => row.kind === 'site' ? <Bdi>{`PHP ${row.phpMinimum} – ${row.phpMaximum}`}</Bdi>
        : t('applications.server.container', { memory: formatMib(row.memoryMb, locale) }),
    },
    { id: 'version', header: t('applications.version'), phone: 'under', cell: row => <Bdi className="tabular-nums">{row.versions[0]}</Bdi> },
    { id: 'license', header: t('applications.server.license'), phone: 'under', cell: row => <Bdi>{row.license}</Bdi> },
    {
      id: 'offered', header: t('applications.server.offered'), mobileRole: 'detail',
      cell: row => row.kind === 'site'
        ? (
            <Switch checked={!view?.withheld.includes(row.id)} disabled={busy} label={t('applications.server.offerNamed', { name: row.name })} labelHidden
              onCheckedChange={next => void offer(row.id, next)} />
          )
        : <span className="text-muted">{t('applications.server.onlyHere')}</span>,
    },
  ]

  const installedColumns: readonly DataTableColumn<InstalledRow>[] = [
    {
      id: 'name', header: t('applications.application'), sortValue: row => nameOf(row.application).toLowerCase(), mobileRole: 'primary',
      cell: row => (
        <div className="grid gap-1">
          <bdi className="font-semibold text-text">{nameOf(row.application)}</bdi>
          {row.address && <Bdi className="font-mono text-[13px] leading-(--ds-lh-13) text-muted">{row.address}</Bdi>}
        </div>
      ),
    },
    { id: 'account', header: t('applications.server.account'), sortValue: row => row.username, phone: 'under', cell: row => <Tech>{row.username}</Tech> },
    {
      id: 'created', header: t('applications.installedOn'), sortValue: row => row.createdAt, phone: 'opposite',
      cell: row => <TimestampCell value={row.createdAt} locale={locale} />,
    },
  ]

  const installedActions: readonly RowAction<InstalledRow>[] = [{
    id: 'more',
    action: row => (
      <ActionMenu items={[
        ...(row.address ? [{
          id: 'open', label: t('applications.open'), icon: <ExternalLink className="size-4" />,
          onSelect: () => { window.open(row.address!, '_blank', 'noopener') },
        }] : []),
        ...(row.application === 'wordpress' ? [] : [{
          id: 'update', label: t('applications.server.update'), icon: <ArrowUpCircle className="size-4" />, disabled: busy,
          onSelect: () => void act(() => start(row.username, { action: 'update', id: row.id }, t('applications.updated', { name: nameOf(row.application) }))),
        }]),
        { id: 'remove', label: t('applications.remove'), icon: <Trash2 className="size-4" />, destructive: true, disabled: busy, onSelect: () => setRemoving(row) },
      ]} />
    ),
  }]

  const sites = view?.applications.filter((app): app is SiteApplicationOffer => app.kind === 'site') ?? []

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={view && <LiveReadState state={view.state === 'read' ? 'verified' : 'host-gated'} />}
        primaryAction={{
          label: t('applications.server.installFor'), icon: <Plus className="size-4" />, disabled: busy || !sites.length, onClick: () => setChoosing(true),
        }}
        secondaryActions={[
          { id: 'check', label: t('applications.server.check'), icon: <RefreshCw className="size-4" />, disabled: busy, onSelect: () => void check() },
          { id: 'import', label: t('applications.server.import'), icon: <FileUp className="size-4" />, disabled: busy, onSelect: () => setImporting(true) },
        ]}
      />
      <ApiErrorBanner error={failure ?? (readError ? parseApiFailure(readError, locale) : null)} onRetry={() => { setFailure(null); void reload() }} locale={locale} />
      {run.job && <JobProgress job={run.job} />}
      <RunningJobs kindPrefix="application." except={run.job?.id} />

      {view ? (
        <>
          <Tabs items={[
            {
              value: 'offered',
              label: t('applications.server.applications'),
              content: (
                <div className="space-y-6">
                  <DataTable rows={view.applications} columns={offerColumns} getRowId={row => row.id} getRowLabel={row => row.name}
                    {...(view.state === 'read' ? { emptyTitle: t('applications.server.empty') } : {
                      emptyTitle: t('applications.server.noIndex'),
                      emptyDescription: reasonLabel(locale, view.reason) ?? t('applications.server.noIndexDesc'),
                      emptyAction: <Button variant="secondary" disabled={busy} onClick={() => void check()}>{t('applications.server.check')}</Button>,
                    })} />
                  <Card>
                    <CardHeader title={t('applications.server.index')} />
                    <CardBody>
                      <FactGrid columns={4} items={[
                        { id: 'issued', label: t('applications.server.issuedAt'), value: <TimestampCell value={view.issuedAt} locale={locale} /> },
                        { id: 'checked', label: t('applications.server.checkedAt'), value: <TimestampCell value={view.checkedAt} locale={locale} /> },
                        { id: 'sequence', label: t('applications.server.sequence'), value: view.sequence ?? '—', technical: true },
                        { id: 'key', label: t('applications.server.key'), value: view.keyId ?? '—', technical: true },
                      ]} />
                      {view.leftOut > 0 && (
                        <p className="mt-4 text-[14px] leading-(--ds-lh-14) text-text-2">{t('applications.server.leftOut', { count: view.leftOut })}</p>
                      )}
                    </CardBody>
                  </Card>
                </div>
              ),
            },
            {
              value: 'installed',
              label: t('applications.server.installed'),
              content: (
                <DataTable rows={view.installed} columns={installedColumns} rowActions={installedActions} getRowId={row => row.id}
                  getRowLabel={row => `${nameOf(row.application)} (${row.username})`} emptyTitle={t('applications.server.noneInstalled')} />
              ),
            },
          ]} />
        </>
      ) : loading && <TableSkeleton rows={8} columns={4} />}

      {importing && <ImportDialog onClose={() => setImporting(false)} onDone={reload} />}
      {choosing && (
        <ChooseDialog apps={sites} onClose={() => setChoosing(false)}
          onChosen={async (username, app) => {
            setInstalling({ username, app, view: await apiGet<AccountApplications>(`${URL}/accounts/${encodeURIComponent(username)}`) })
          }} />
      )}
      {installing && (
        <InstallApplicationDialog app={installing.app} sites={installing.view.sites} installed={installing.view.installed}
          onClose={() => setInstalling(null)}
          onInstall={request => start(installing.username, request, t('applications.installedDone', { name: installing.app.name }))} />
      )}
      {removing && (
        <ConfirmDialog open reversible={false} destructive onOpenChange={() => setRemoving(null)}
          title={t('applications.removeTitle')} description={t('applications.server.removeDesc')}
          targetLabel={`${nameOf(removing.application)} (${removing.username})`} confirmLabel={t('applications.remove')}
          onConfirm={() => start(removing.username, { action: 'remove', id: removing.id }, t('applications.removed', { name: nameOf(removing.application) }))} />
      )}
    </div>
  )
}

function ImportDialog({ onClose, onDone }: { readonly onClose: () => void; readonly onDone: () => Promise<unknown> }) {
  const { t } = useI18n()
  const { pushToast } = useToast()
  const [file, setFile] = useState<File | null>(null)
  return (
    <FormDialog title={t('applications.server.import')} description={t('applications.server.importDesc')} submitLabel={t('applications.server.importSubmit')}
      ready={!!file} onClose={onClose}
      onSubmit={async () => {
        await apiPost<ServerApplications>(`${URL}/index`, { index: await file!.text() })
        pushToast({ title: t('applications.server.imported'), tone: 'ok' })
        await onDone()
      }}>
      <Field label={t('applications.server.file')} required>
        {({ id }) => <input id={id} type="file" accept="application/json,.json" className="ds-input" onChange={event => setFile(event.target.files?.[0] ?? null)} />}
      </Field>
    </FormDialog>
  )
}

interface ChooseDialogProps {
  readonly apps: readonly SiteApplicationOffer[]
  readonly onClose: () => void
  readonly onChosen: (username: string, app: SiteApplicationOffer) => Promise<void>
}

/** For whom, and which application: the sites it can go into come from the account. */
function ChooseDialog({ apps, onClose, onChosen }: ChooseDialogProps) {
  const { t } = useI18n()
  const { data } = useLiveResource(signal => apiGet<{
    readonly accounts: readonly { readonly username: string; readonly primaryDomain?: string; readonly status: string }[]
  }>('/api/accounts', { signal }))
  const [username, setUsername] = useState('')
  const [appId, setAppId] = useState(apps[0]?.id ?? '')
  const accounts = useMemo(() => (data?.accounts ?? []).filter(one => one.status === 'active')
    .map(one => ({ value: one.username, label: one.username, description: one.primaryDomain })), [data])
  const app = apps.find(one => one.id === appId)
  return (
    <FormDialog title={t('applications.server.installFor')} submitLabel={t('applications.server.next')} ready={!!username && !!app} onClose={onClose}
      onSubmit={() => onChosen(username, app!)}>
      <Field label={t('applications.server.account')} required>
        {({ id }) => <Combobox id={id} value={username} onChange={setUsername} options={accounts} />}
      </Field>
      <Field label={t('applications.application')} required>
        {({ id }) => <Select id={id} value={appId} onValueChange={setAppId} options={apps.map(one => ({ value: one.id, label: one.name }))} />}
      </Field>
    </FormDialog>
  )
}
