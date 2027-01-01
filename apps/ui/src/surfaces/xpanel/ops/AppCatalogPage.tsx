import { ArrowUpCircle, ExternalLink, LogIn, Trash2, WandSparkles } from 'lucide-react'
import { useCallback, useId, useMemo, useRef, useState } from 'react'
import { useNavigate } from 'react-router'
import {
  ActionMenu,
  Bdi,
  Button,
  Card,
  ConfirmDialog,
  DataTable,
  DateCell,
  EmptyState,
  SearchField,
  Skeleton,
  StatusBadge,
  useToast,
  type DataTableColumn,
  type RowAction,
} from '../../../components/index.ts'
import { JobProgress, RunningJobs } from '../../../components/ProgressMeter.tsx'
import { apiGet, apiPost } from '../../../lib/api-client.ts'
import { formatDateTime } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { useJobRun } from '../../../lib/jobs.ts'
import { useLiveResource } from '../../../lib/live-resource.ts'
import {
  ApplicationIcon,
  InstallApplicationDialog,
  type AccountApplications,
  type InstallRequest,
  type InstalledApplication,
  type SiteApplicationOffer,
} from '../../Applications.tsx'
import { OpsPageShell, formatApiError, type WorkspacePageProps } from './shared.tsx'

/** A list this long gets a search field. */
const SEARCH_FROM = 10

interface Started {
  readonly job: { readonly id: string }
}

export function AppCatalogPage(props: WorkspacePageProps) {
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const navigate = useNavigate()
  const { data: view, loading, error, reload } = useLiveResource(
    signal => apiGet<AccountApplications>('/api/account/applications', { signal }),
    { topics: ['state', 'job'] },
  )
  const run = useJobRun()
  const { follow } = run
  const [installing, setInstalling] = useState<SiteApplicationOffer | null>(null)
  const [removing, setRemoving] = useState<InstalledApplication | null>(null)
  const [query, setQuery] = useState('')
  const searchRef = useRef<HTMLInputElement>(null)
  const listId = useId()

  /** The request answers once the change is checked; its job then shows on the page until it ends. */
  const start = useCallback(async (change: InstallRequest | { readonly action: 'update' | 'remove'; readonly id: string }, done: string) => {
    const started = await apiPost<Started>('/api/account/applications/jobs', change)
    void follow(Promise.resolve(started))
      .then(() => pushToast({ title: done, tone: 'ok' }), () => {})
      .finally(() => void reload())
    await reload()
  }, [follow, pushToast, reload])

  const update = useCallback((row: InstalledApplication) => {
    start({ action: 'update', id: row.id }, t('applications.updated', { name: row.name })).catch((err: unknown) => {
      pushToast({ title: formatApiError(err, t('states.errorDefaultBody')).message, tone: 'bad' })
    })
  }, [start, pushToast, t])

  const columns = useMemo<DataTableColumn<InstalledApplication>[]>(() => [
    {
      id: 'name',
      header: t('applications.application'),
      sortValue: row => row.name.toLowerCase(),
      mobileRole: 'primary',
      cell: row => (
        <div className="grid gap-1">
          <bdi className="font-semibold text-text">{row.name}</bdi>
          <Bdi className="font-mono text-[13px] leading-(--ds-lh-13) text-muted">{row.path ? `${row.domain}/${row.path}` : row.domain}</Bdi>
        </div>
      ),
    },
    {
      id: 'version',
      header: t('applications.version'),
      phone: 'under',
      cell: row => row.version
        ? <Bdi className="tabular-nums">{row.nextVersion ? `${row.version} → ${row.nextVersion}` : row.version}</Bdi>
        : t('applications.versionUnread'),
    },
    {
      id: 'state',
      header: t('applications.state'),
      phone: 'opposite',
      cell: row => row.jobId ? <StatusBadge tone="info" label={t('applications.working')} />
        : row.nextVersion ? <StatusBadge tone="warn" label={t('applications.updateReady')} />
          : <StatusBadge tone="ok" label={t('applications.ready')} />,
    },
    {
      id: 'created',
      header: t('applications.installedOn'),
      sortValue: row => row.createdAt,
      mobileRole: 'secondary',
      cell: row => <DateCell>{formatDateTime(row.createdAt, locale)}</DateCell>,
    },
  ], [t, locale])

  const rowActions = useMemo<readonly RowAction<InstalledApplication>[]>(() => [
    {
      id: 'open',
      phone: 'none',
      action: row => (
        <Button variant="secondary" size="sm" leadingIcon={<ExternalLink className="size-3.5" />}
          onClick={() => window.open(row.address, '_blank', 'noopener')}>
          {t('applications.open')}
        </Button>
      ),
    },
    {
      id: 'more',
      action: row => (
        <ActionMenu items={[
          { id: 'open', label: t('applications.open'), icon: <ExternalLink className="size-4" />, onSelect: () => { window.open(row.address, '_blank', 'noopener') } },
          ...(row.managedBy === 'wordpress' ? [{
            id: 'manage', label: t('applications.manage'), icon: <WandSparkles className="size-4" />,
            onSelect: () => void navigate(`/software/wordpress?site=${encodeURIComponent(`${row.domainId}/${row.path}`)}`),
          }] : row.adminAddress ? [{
            id: 'admin', label: t('applications.openAdmin'), icon: <LogIn className="size-4" />,
            onSelect: () => { window.open(row.adminAddress!, '_blank', 'noopener') },
          }] : []),
          ...(row.nextVersion ? [{
            id: 'update', label: t('applications.updateTo', { version: row.nextVersion }), icon: <ArrowUpCircle className="size-4" />,
            disabled: !!row.jobId, onSelect: () => update(row),
          }] : []),
          {
            id: 'remove', label: t('applications.remove'), icon: <Trash2 className="size-4" />, destructive: true,
            disabled: !!row.jobId, onSelect: () => setRemoving(row),
          },
        ]} />
      ),
    },
  ], [t, navigate, update])

  const offers = view?.applications ?? []
  const wanted = query.trim().toLowerCase()
  const shown = offers.filter(app => !wanted
    || [app.name, app.summary[locale], t(`applications.category.${app.category}`)].some(text => text.toLowerCase().includes(wanted)))

  return (
    <OpsPageShell
      {...props}
      loading={loading && !view}
      error={error ? formatApiError(error, t('applications.unread')) : null}
      onRetry={() => void reload()}
    >
      {run.job && <JobProgress job={run.job} />}
      <RunningJobs kindPrefix="application." except={run.job?.id} />
      {view ? (
        <>
          {view.installed.length > 0 && (
            <section className="grid gap-4">
              <h2 className="text-[20px] leading-(--ds-lh-20) font-semibold text-text">{t('applications.installed')}</h2>
              <DataTable rows={view.installed} columns={columns} rowActions={rowActions} searchable={view.installed.length >= SEARCH_FROM}
                getRowId={row => row.id} getRowLabel={row => `${row.name} (${row.domain}${row.path && `/${row.path}`})`} />
            </section>
          )}
          <section className="grid gap-4">
            <div className="flex flex-wrap items-center gap-x-4 gap-y-3">
              <h2 className="grow text-[20px] leading-(--ds-lh-20) font-semibold text-text">{t('applications.offered')}</h2>
              {offers.length >= SEARCH_FROM && (
                <SearchField ref={searchRef} value={query} onChange={setQuery} controls={listId} placeholder={t('applications.search')}
                  onClear={() => { setQuery(''); searchRef.current?.focus() }} />
              )}
            </div>
            {shown.length ? (
              <ul id={listId} className="grid grid-cols-1 gap-4 @min-[40rem]/page:grid-cols-2 @min-[64rem]/page:grid-cols-3">
                {shown.map(app => (
                  <li key={app.id} className="flex">
                    <Offer app={app} disabled={!view.sites.length} onInstall={() => setInstalling(app)} />
                  </li>
                ))}
              </ul>
            ) : (
              <Card id={listId}>
                {wanted
                  ? <EmptyState title={t('applications.noMatch')} />
                  : <EmptyState title={t(view.indexRead ? 'applications.none' : 'applications.noIndex')} description={t(view.indexRead ? 'applications.noneDesc' : 'applications.noIndexDesc')} />}
              </Card>
            )}
            {offers.length > 0 && !view.sites.length && <p className="text-[14px] leading-(--ds-lh-14) text-text-2">{t('applications.noSite')}</p>}
          </section>
        </>
      ) : !error && <Skeleton heightClass="h-96" />}

      {installing && view && (
        <InstallApplicationDialog app={installing} sites={view.sites} installed={view.installed} onClose={() => setInstalling(null)}
          onInstall={request => start(request, t('applications.installedDone', { name: installing.name }))} />
      )}
      {removing && (
        <ConfirmDialog
          open
          reversible={false}
          destructive
          onOpenChange={() => setRemoving(null)}
          title={t('applications.removeTitle')}
          description={t(removing.database ? 'applications.removeWithDatabase' : 'applications.removeFiles', { database: removing.database ?? '' })}
          targetLabel={`${removing.name} (${removing.path ? `${removing.domain}/${removing.path}` : removing.domain})`}
          confirmLabel={t('applications.remove')}
          onConfirm={() => start({ action: 'remove', id: removing.id }, t('applications.removed', { name: removing.name }))}
        />
      )}
    </OpsPageShell>
  )
}

interface OfferProps {
  readonly app: SiteApplicationOffer
  readonly disabled: boolean
  readonly onInstall: () => void
}

function Offer({ app, disabled, onInstall }: OfferProps) {
  const { locale, t } = useI18n()
  return (
    <Card className="flex grow flex-col gap-4">
      <div className="flex items-center gap-3">
        <ApplicationIcon category={app.category} />
        <div className="grid min-w-0 gap-0.5">
          <h3 className="text-[16px] leading-(--ds-lh-16) font-semibold text-text"><bdi>{app.name}</bdi></h3>
          <p className="text-[13px] leading-(--ds-lh-13) text-muted">
            {t(`applications.category.${app.category}`)} · <Bdi className="tabular-nums">{app.versions[0]}</Bdi>
          </p>
        </div>
      </div>
      <p className="grow text-pretty text-[14px] leading-(--ds-lh-14) text-text-2">{app.summary[locale]}</p>
      <div className="flex flex-wrap items-center gap-2">
        <Button variant="secondary" size="sm" disabled={disabled} aria-label={t('applications.installNamed', { name: app.name })} onClick={onInstall}>
          {t('applications.install')}
        </Button>
        <Button variant="ghost" size="sm" leadingIcon={<ExternalLink className="size-3.5" />} aria-label={t('applications.websiteNamed', { name: app.name })}
          onClick={() => window.open(app.website, '_blank', 'noopener')}>
          {t('applications.website')}
        </Button>
      </div>
    </Card>
  )
}
