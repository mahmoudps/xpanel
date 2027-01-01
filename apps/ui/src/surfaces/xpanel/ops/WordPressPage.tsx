import { ArrowUpCircle, ExternalLink, FileCheck2, KeyRound, LogIn, Plus, Power, PowerOff, RefreshCw, Trash2, UserCog, UserPlus } from 'lucide-react'
import { useCallback, useMemo, useState, type ReactNode } from 'react'
import { useSearchParams } from 'react-router'
import {
  ActionMenu,
  Bdi,
  Button,
  Card,
  CardBody,
  CardHeader,
  Columns,
  ConfirmDialog,
  DataTable,
  DateCell,
  Dialog,
  EmptyState,
  ErrorState,
  Field,
  Input,
  Select,
  Skeleton,
  StatStrip,
  StatusBadge,
  Switch,
  Tabs,
  useToast,
  type DataTableColumn,
  type RowAction,
} from '../../../components/index.ts'
import { JobProgress, RunningJobs } from '../../../components/ProgressMeter.tsx'
import { apiGet, apiPost } from '../../../lib/api-client.ts'
import { formatBytes, formatDateTime } from '../../../lib/formatters.ts'
import { loadNamespace, useI18n } from '../../../lib/i18n.tsx'
import { useJobRun } from '../../../lib/jobs.ts'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { FormDialog } from '../../FormDialog.tsx'
import { OpsPageShell, formatApiError, type WorkspacePageProps } from './shared.tsx'

await loadNamespace('xpanelWordpress')

interface WordPressSite {
  readonly domainId: string
  readonly domain: string
  /** The folder of WordPress below the site's; empty for the site's own. */
  readonly path: string
  readonly version: string
  /** Whether its installation was finished. */
  readonly configured: boolean
}

interface WordPressSites {
  readonly sites: readonly WordPressSite[]
}

interface Extension {
  readonly slug: string
  readonly name: string
  readonly version: string
  readonly active: boolean
  readonly parent?: boolean
  readonly newVersion: string | null
  readonly autoUpdate: boolean
}

interface Person {
  readonly id: number
  readonly login: string
  readonly name: string
  readonly email: string
  readonly roles: readonly string[]
  readonly createdAt: string
}

interface WordPressLook {
  readonly version: string
  readonly newVersion: string | null
  readonly checkedAt: string | null
  readonly title: string
  readonly homeUrl: string
  readonly adminUrl: string
  readonly multisite: boolean
  readonly plugins: readonly Extension[]
  readonly themes: readonly Extension[]
  readonly users: readonly Person[]
  readonly userCount: number
  readonly roles: readonly string[]
  readonly defaultRole: string
  readonly pageCache: boolean
  readonly objectCache: string | null
  readonly health: {
    readonly php: string
    readonly databaseServer: string
    readonly databaseBytes: number
    readonly loadedOptionsBytes: number
    readonly https: boolean
    readonly debugShown: boolean
    readonly searchHidden: boolean
    readonly lateTasks: number
  }
}

interface FileCheck {
  readonly differ: readonly string[]
  readonly differCount: number
  readonly unchecked: readonly string[]
}

interface WordPressLink {
  readonly url: string
}

type Part = 'plugin' | 'theme'
type Change = { readonly action: string } & Record<string, unknown>
type Send = <T>(change: Change, done?: string) => Promise<T>
type Task =
  | { readonly of: 'install'; readonly part: Part }
  | { readonly of: 'delete'; readonly part: Part; readonly item: Extension }
  | { readonly of: 'add-user' }
  | { readonly of: 'password' | 'role' | 'delete-user'; readonly person: Person }
  | { readonly of: 'files'; readonly found: FileCheck }

/** WordPress loads this much with every page; more makes every page slow. */
const LOADED_OPTIONS_LIMIT = 1024 * 1024
/** What the agent calls the object cache it connects itself. */
const OWN_OBJECT_CACHE = 'Redis Object Cache Drop-In'

const keyOf = (site: WordPressSite) => `${site.domainId}/${site.path}`
const addressOf = (site: WordPressSite) => site.path ? `${site.domain}/${site.path}` : site.domain

export function WordPressPage(props: WorkspacePageProps) {
  const { t } = useI18n()
  const [params, setParams] = useSearchParams()
  const { data, loading, error, reload } = useLiveResource(
    signal => apiGet<WordPressSites>('/api/account/wordpress', { signal }),
    { topics: ['state', 'job'] },
  )
  const sites = data?.sites ?? []
  const site = sites.find(one => keyOf(one) === params.get('site'))
    ?? sites.find(one => one.configured) ?? sites[0]

  if (!site) {
    return (
      <OpsPageShell
        {...props}
        loading={loading && !data}
        error={error ? formatApiError(error, t('xpanelWordpress.unread')) : null}
        onRetry={() => void reload()}
      >
        <Card>
          <EmptyState title={t('xpanelWordpress.empty')} description={t('xpanelWordpress.emptyDesc')} />
        </Card>
      </OpsPageShell>
    )
  }
  const picker = sites.length > 1 && (
    <div className="w-full max-w-md">
      <Field label={t('xpanelWordpress.site')}>
        {({ id }) => (
          <Select id={id} value={keyOf(site)}
            onValueChange={next => setParams({ site: next }, { replace: true })}
            options={sites.map(one => ({ value: keyOf(one), label: addressOf(one), technical: true }))} />
        )}
      </Field>
    </div>
  )
  return site.configured
    ? <OneWordPress key={keyOf(site)} {...props} site={site} picker={picker} />
    : (
        <OpsPageShell {...props}>
          {picker}
          <ErrorState tone="warn" title={t('xpanelWordpress.unfinished')} message={t('xpanelWordpress.unfinishedDesc')} />
        </OpsPageShell>
      )
}

interface OneWordPressProps extends WorkspacePageProps {
  readonly site: WordPressSite
  readonly picker: ReactNode
}

function OneWordPress({ site, picker, ...props }: OneWordPressProps) {
  const { t } = useI18n()
  const { pushToast } = useToast()
  const url = `/api/account/wordpress/${site.domainId}`
  const { data: view, loading, error, reload } = useLiveResource(
    signal => apiGet<WordPressLook>(`${url}?path=${encodeURIComponent(site.path)}`, { signal }),
    { topics: ['job'], deps: [url, site.path] },
  )
  const run = useJobRun()
  const [busy, setBusy] = useState<string | null>(null)
  const [task, setTask] = useState<Task | null>(null)
  const { follow } = run

  const fail = useCallback((err: unknown) => {
    pushToast({ title: formatApiError(err, t('xpanelWordpress.failed')).message, tone: 'bad' })
  }, [pushToast, t])

  const send = useCallback<Send>(async (change, done) => {
    const answer = await follow<never>(apiPost(url, { ...change, path: site.path }))
    if (done) pushToast({ title: done, tone: 'ok' })
    await reload()
    return answer
  }, [follow, url, site.path, pushToast, reload])

  /** One change from a button or a switch, whose failure shows as a message. */
  const act = useCallback(async (name: string, work: () => Promise<unknown>) => {
    setBusy(name)
    try {
      await work()
    } catch (err) {
      fail(err)
      await reload()
    } finally {
      setBusy(null)
    }
  }, [fail, reload])

  const signIn = useCallback((login?: string) => {
    // The tab opens with the click itself: a browser blocks one that opens after an answer.
    const tab = window.open('', '_blank')
    void act('sign-in', async () => {
      try {
        const link = await apiPost<WordPressLink>(`${url}/sign-in`, { path: site.path, ...(login && { login }) })
        if (!tab) throw new Error(t('xpanelWordpress.tabBlocked'))
        tab.opener = null
        tab.location.replace(link.url)
      } catch (err) {
        tab?.close()
        throw err
      }
    })
  }, [act, url, site.path, t])

  const running = run.job?.status === 'queued' || run.job?.status === 'running'
  const still = busy !== null || running
  const close = () => setTask(null)

  return (
    <OpsPageShell
      {...props}
      loading={loading && !view}
      error={error ? formatApiError(error, t('xpanelWordpress.unread')) : null}
      onRetry={() => void reload()}
      primaryAction={{
        label: t('xpanelWordpress.signIn'),
        icon: <LogIn className="size-4" />,
        disabled: !view || still,
        onClick: () => signIn(),
      }}
      secondaryActions={[
        {
          id: 'open',
          label: t('xpanelWordpress.open'),
          icon: <ExternalLink className="size-4" />,
          disabled: !view?.homeUrl,
          onSelect: () => { window.open(view?.homeUrl, '_blank', 'noopener') },
        },
        {
          id: 'refresh',
          label: t('xpanelWordpress.refresh'),
          icon: <RefreshCw className="size-4" />,
          disabled: still,
          onSelect: () => void act('refresh', async () => {
            await apiGet(`${url}?path=${encodeURIComponent(site.path)}&refresh=true`)
            await reload()
          }),
        },
        {
          id: 'files',
          label: t('xpanelWordpress.checkFiles'),
          icon: <FileCheck2 className="size-4" />,
          disabled: still,
          onSelect: () => void act('files', async () => {
            setTask({ of: 'files', found: await send<FileCheck>({ action: 'check-files' }) })
          }),
        },
      ]}
    >
      {picker}
      {run.job && <JobProgress job={run.job} />}
      <RunningJobs kindPrefix="application.wordpress" except={run.job?.id} />
      {busy === 'files' && <p role="status" className="text-[14px] leading-(--ds-lh-14) text-muted">{t('xpanelWordpress.checkingFiles')}</p>}
      {view ? (
        <>
          <Numbers view={view} />
          <Tabs items={[
            { value: 'state', label: t('xpanelWordpress.tab.state'), content: <State view={view} still={still} act={act} send={send} /> },
            ...(['plugin', 'theme'] as const).map(part => ({
              value: part,
              label: t(`xpanelWordpress.tab.${part}`),
              content: <Extensions part={part} items={part === 'plugin' ? view.plugins : view.themes} still={still} act={act} send={send} onTask={setTask} />,
            })),
            { value: 'users', label: t('xpanelWordpress.tab.users'), content: <People view={view} still={still} onSignIn={signIn} onTask={setTask} /> },
          ]} />
        </>
      ) : !error && <Skeleton heightClass="h-96" />}

      {task?.of === 'install' && <InstallDialog part={task.part} onClose={close} send={send} />}
      {task?.of === 'add-user' && view && <PersonDialog view={view} onClose={close} send={send} />}
      {task?.of === 'password' && <PasswordDialog person={task.person} onClose={close} send={send} />}
      {task?.of === 'role' && view && <RoleDialog view={view} person={task.person} onClose={close} send={send} />}
      {task?.of === 'delete-user' && view && <DeletePersonDialog view={view} person={task.person} onClose={close} send={send} />}
      {task?.of === 'files' && (
        <Dialog open onOpenChange={(open) => { if (!open) close() }} title={t('xpanelWordpress.files.title')}
          description={t(task.found.differCount ? 'xpanelWordpress.files.differ' : 'xpanelWordpress.files.same', { count: task.found.differCount })}
          footer={<Button variant="secondary" onClick={close}>{t('common.close')}</Button>}>
          <div className="grid gap-4 text-[14px] leading-(--ds-lh-14) text-text-2">
            {task.found.differ.length > 0 && (
              <ul className="grid max-h-80 gap-1 overflow-y-auto wrap-anywhere">
                {task.found.differ.map(file => <li key={file}><Bdi className="font-mono text-[13px]">{file}</Bdi></li>)}
              </ul>
            )}
            {task.found.unchecked.length > 0 && (
              <p>{t('xpanelWordpress.files.unchecked')} <Names of={task.found.unchecked} /></p>
            )}
          </div>
        </Dialog>
      )}
      <ConfirmDialog
        reversible={false}
        open={task?.of === 'delete'}
        onOpenChange={(open) => { if (!open) close() }}
        title={t(task?.of === 'delete' && task.part === 'theme' ? 'xpanelWordpress.deleteTheme' : 'xpanelWordpress.deletePlugin')}
        description={t('xpanelWordpress.deleteDesc')}
        targetLabel={task?.of === 'delete' ? task.item.name : ''}
        confirmLabel={t('xpanelWordpress.delete')}
        destructive
        onConfirm={async () => {
          if (task?.of === 'delete') await send({ action: 'delete', part: task.part, slug: task.item.slug }, t('xpanelWordpress.deleted'))
        }}
      />
    </OpsPageShell>
  )
}

const newer = (items: readonly Extension[]) => items.filter(item => item.newVersion)

/** Names in a row as the language joins them, each in its own direction. */
function Names({ of }: { readonly of: readonly string[] }) {
  const { locale } = useI18n()
  return new Intl.ListFormat(locale).formatToParts(of).map((part, index) =>
    part.type === 'element' ? <bdi key={index}>{part.value}</bdi> : part.value)
}

function Numbers({ view }: { readonly view: WordPressLook }) {
  const { locale, t } = useI18n()
  const count = (view.newVersion ? 1 : 0) + newer(view.plugins).length + newer(view.themes).length
  return (
    <StatStrip items={[
      {
        id: 'version',
        label: t('xpanelWordpress.version'),
        value: <Bdi>{view.version}</Bdi>,
        helper: <bdi>{view.title}</bdi>,
        badge: view.newVersion
          ? { tone: 'warn', label: t('xpanelWordpress.available', { version: view.newVersion }) }
          : { tone: 'ok', label: t('xpanelWordpress.newest') },
      },
      {
        id: 'updates',
        label: t('xpanelWordpress.updates'),
        value: count,
        helper: view.checkedAt
          ? t('xpanelWordpress.checkedAt', { at: formatDateTime(view.checkedAt, locale) })
          : t('xpanelWordpress.neverChecked'),
      },
      {
        id: 'plugins',
        label: t('xpanelWordpress.activePlugins'),
        value: view.plugins.filter(plugin => plugin.active).length,
        helper: t('xpanelWordpress.ofInstalled', { count: view.plugins.length }),
      },
      {
        id: 'database',
        label: t('xpanelWordpress.databaseSize'),
        value: formatBytes(view.health.databaseBytes, locale),
        helper: <Bdi>{`PHP ${view.health.php}`}</Bdi>,
      },
    ]} />
  )
}

interface PartProps {
  readonly still: boolean
  readonly act: (name: string, work: () => Promise<unknown>) => Promise<void>
  readonly send: Send
}

function State({ view, still, act, send }: PartProps & { readonly view: WordPressLook }) {
  const { locale, t } = useI18n()
  const update = (change: Change) => void act('update', () => send(change, t('xpanelWordpress.updated')))
  const [plugins, themes] = [newer(view.plugins), newer(view.themes)]
  const rows = [
    view.newVersion && { id: 'core', title: 'WordPress', note: <Bdi>{`${view.version} → ${view.newVersion}`}</Bdi>, change: { action: 'update-core' } },
    plugins.length > 0 && {
      id: 'plugin', title: t('xpanelWordpress.pluginCount', { count: plugins.length }), note: <Names of={plugins.map(item => item.name)} />,
      change: { action: 'update', part: 'plugin', slugs: plugins.map(item => item.slug) },
    },
    themes.length > 0 && {
      id: 'theme', title: t('xpanelWordpress.themeCount', { count: themes.length }), note: <Names of={themes.map(item => item.name)} />,
      change: { action: 'update', part: 'theme', slugs: themes.map(item => item.slug) },
    },
  ].filter(row => !!row)

  const { health } = view
  const findings = [
    health.debugShown && 'debug',
    !health.https && 'http',
    health.lateTasks > 0 && 'late',
    health.loadedOptionsBytes > LOADED_OPTIONS_LIMIT && 'options',
    health.searchHidden && 'hidden',
  ].filter(finding => finding !== false)
  const values = { count: health.lateTasks, size: formatBytes(health.loadedOptionsBytes, locale) }
  const taken = view.objectCache !== null && view.objectCache !== OWN_OBJECT_CACHE

  return (
    <Columns split="7:5">
      <Card>
        <CardHeader title={t('xpanelWordpress.updates')} subtitle={t('xpanelWordpress.updatesNote')} />
        <CardBody>
          {rows.length === 0 ? <p className="text-[14px] leading-(--ds-lh-14) text-text-2">{t('xpanelWordpress.noUpdates')}</p> : (
            <ul className="divide-y divide-line">
              {rows.map(row => (
                <li key={row.id} className="flex items-center justify-between gap-4 py-3 first:pt-0 last:pb-0">
                  <div className="grid min-w-0 gap-1">
                    <span className="font-semibold text-text">{row.title}</span>
                    <span className="text-[13px] leading-(--ds-lh-13) text-muted wrap-anywhere">{row.note}</span>
                  </div>
                  <Button variant="secondary" size="sm" className="shrink-0" disabled={still}
                    leadingIcon={<ArrowUpCircle className="size-3.5" />} onClick={() => update(row.change)}>
                    {t('xpanelWordpress.update')}
                  </Button>
                </li>
              ))}
            </ul>
          )}
        </CardBody>
      </Card>
      <Card>
        <CardHeader title={t('xpanelWordpress.speed')} />
        <CardBody>
          <div className="grid gap-4">
            <Switch label={t('xpanelWordpress.pageCache')} description={t('xpanelWordpress.pageCacheNote')}
              checked={view.pageCache} disabled={still}
              onCheckedChange={enabled => void act('page-cache', () => send({ action: 'page-cache', enabled }, t('xpanelWordpress.saved')))} />
            <Switch label={t('xpanelWordpress.objectCache')}
              description={taken ? t('xpanelWordpress.objectCacheTaken', { name: view.objectCache ?? '' }) : t('xpanelWordpress.objectCacheNote')}
              checked={view.objectCache !== null} disabled={still || taken}
              onCheckedChange={enabled => void act('object-cache', () => send({ action: 'object-cache', enabled }, t('xpanelWordpress.saved')))} />
          </div>
        </CardBody>
      </Card>
      <Card>
        <CardHeader title={t('xpanelWordpress.health')} />
        <CardBody>
          {findings.length === 0 ? <StatusBadge tone="ok" label={t('xpanelWordpress.healthy')} /> : (
            <ul className="grid gap-4 @min-[50rem]/page:grid-cols-3">
              {findings.map(finding => (
                <li key={finding} className="grid content-start gap-1">
                  <span className="font-semibold text-text">{t(`xpanelWordpress.finding.${finding}.title`, values)}</span>
                  <span className="text-[13px] leading-(--ds-lh-13) text-text-2">{t(`xpanelWordpress.finding.${finding}.advice`)}</span>
                </li>
              ))}
            </ul>
          )}
        </CardBody>
      </Card>
    </Columns>
  )
}

interface ExtensionsProps extends PartProps {
  readonly part: Part
  readonly items: readonly Extension[]
  readonly onTask: (task: Task) => void
}

function Extensions({ part, items, still, act, send, onTask }: ExtensionsProps) {
  const { t } = useI18n()
  const isPlugin = part === 'plugin'

  const columns = useMemo<DataTableColumn<Extension>[]>(() => [
    {
      id: 'name',
      header: t(`xpanelWordpress.${part}`),
      sortValue: row => row.name.toLowerCase(),
      mobileRole: 'primary',
      cell: row => <bdi className="font-semibold text-text">{row.name}</bdi>,
    },
    {
      id: 'version',
      header: t('xpanelWordpress.version'),
      phone: 'under',
      cell: row => (
        <div className="grid gap-1">
          <Bdi className="tabular-nums">{row.newVersion ? `${row.version} → ${row.newVersion}` : row.version}</Bdi>
          {row.autoUpdate && <span className="text-[13px] leading-(--ds-lh-13) text-muted">{t('xpanelWordpress.autoUpdate')}</span>}
        </div>
      ),
    },
    {
      id: 'state',
      header: t('xpanelWordpress.state'),
      sortValue: row => row.active ? 0 : 1,
      phone: 'opposite',
      cell: row => row.active ? <StatusBadge tone="ok" label={t('xpanelWordpress.active')} />
        : row.parent ? <StatusBadge tone="neutral" label={t('xpanelWordpress.parent')} />
          : <StatusBadge tone="neutral" label={t('xpanelWordpress.inactive')} />,
    },
  ], [t, part])

  const change = useCallback((change: Change, done = t('xpanelWordpress.saved')) => {
    void act('extension', () => send({ part, ...change }, done))
  }, [act, send, part, t])

  const update = useCallback((row: Extension) => change({ action: 'update', slugs: [row.slug] }, t('xpanelWordpress.updated')), [change, t])

  const rowActions = useMemo<readonly RowAction<Extension>[]>(() => [
    {
      id: 'update',
      phone: 'none',
      action: row => row.newVersion && (
        <Button variant="secondary" size="sm" disabled={still} leadingIcon={<ArrowUpCircle className="size-3.5" />}
          onClick={() => update(row)}>
          {t('xpanelWordpress.update')}
        </Button>
      ),
    },
    {
      id: 'more',
      action: row => (
        <ActionMenu items={[
          ...(row.newVersion ? [{
            id: 'update', label: t('xpanelWordpress.update'), icon: <ArrowUpCircle className="size-4" />, disabled: still, onSelect: () => update(row),
          }] : []),
          ...(row.active ? [] : [{
            id: 'activate', label: t('xpanelWordpress.activate'), icon: <Power className="size-4" />, disabled: still,
            onSelect: () => change({ action: 'activate', slug: row.slug }),
          }]),
          ...(row.active && isPlugin ? [{
            id: 'deactivate', label: t('xpanelWordpress.deactivate'), icon: <PowerOff className="size-4" />, disabled: still,
            onSelect: () => void act('extension', () => send({ action: 'deactivate', slug: row.slug }, t('xpanelWordpress.saved'))),
          }] : []),
          {
            id: 'auto', label: t(row.autoUpdate ? 'xpanelWordpress.autoOff' : 'xpanelWordpress.autoOn'), icon: <RefreshCw className="size-4" />, disabled: still,
            onSelect: () => change({ action: 'auto-update', slug: row.slug, enabled: !row.autoUpdate }),
          },
          {
            id: 'delete', label: t('xpanelWordpress.delete'), icon: <Trash2 className="size-4" />, destructive: true,
            disabled: still || row.active || row.parent, onSelect: () => onTask({ of: 'delete', part, item: row }),
          },
        ]} />
      ),
    },
  ], [t, part, isPlugin, still, act, send, change, update, onTask])

  return (
    <DataTable
      rows={items}
      columns={columns}
      rowActions={rowActions}
      getRowId={row => row.slug}
      getRowLabel={row => row.name}
      searchable={items.length > 10}
      searchPlaceholder={t(isPlugin ? 'xpanelWordpress.searchPlugins' : 'xpanelWordpress.searchThemes')}
      searchMatcher={(row, q) => `${row.name} ${row.slug}`.toLowerCase().includes(q)}
      emptyTitle={t('xpanelWordpress.noPlugins')}
      toolbarExtra={(
        <Button variant="secondary" size="sm" disabled={still} leadingIcon={<Plus className="size-4" />} onClick={() => onTask({ of: 'install', part })}>
          {t(isPlugin ? 'xpanelWordpress.addPlugin' : 'xpanelWordpress.addTheme')}
        </Button>
      )}
    />
  )
}

function useRoleLabel() {
  const { t } = useI18n()
  return useCallback((role: string) => {
    const key = `xpanelWordpress.role.${role}`
    const label = t(key)
    // Plugins bring roles of their own, which have the name they gave them.
    return label === key ? role : label
  }, [t])
}

interface PeopleProps {
  readonly view: WordPressLook
  readonly still: boolean
  readonly onSignIn: (login: string) => void
  readonly onTask: (task: Task) => void
}

function People({ view, still, onSignIn, onTask }: PeopleProps) {
  const { locale, t } = useI18n()
  const roleLabel = useRoleLabel()

  const columns = useMemo<DataTableColumn<Person>[]>(() => [
    {
      id: 'login',
      header: t('xpanelWordpress.user'),
      sortValue: row => row.login.toLowerCase(),
      mobileRole: 'primary',
      cell: row => (
        <div className="grid gap-1">
          <Bdi className="font-semibold text-text">{row.login}</Bdi>
          {row.name !== row.login && <bdi className="text-[13px] leading-(--ds-lh-13) text-muted">{row.name}</bdi>}
        </div>
      ),
    },
    { id: 'email', header: t('xpanelWordpress.email'), phone: 'under', cell: row => <Bdi className="wrap-anywhere">{row.email}</Bdi> },
    {
      id: 'role',
      header: t('xpanelWordpress.roleOf'),
      sortValue: row => row.roles[0] ?? '',
      phone: 'opposite',
      cell: row => <bdi>{row.roles.map(roleLabel).join(', ') || '—'}</bdi>,
    },
    {
      id: 'createdAt',
      header: t('xpanelWordpress.createdAt'),
      sortValue: row => row.createdAt,
      cell: row => <DateCell>{formatDateTime(row.createdAt, locale)}</DateCell>,
    },
  ], [t, locale, roleLabel])

  const rowActions = useMemo<readonly RowAction<Person>[]>(() => [
    {
      id: 'sign-in',
      action: row => (
        <Button variant="secondary" size="sm" disabled={still} leadingIcon={<LogIn className="size-3.5" />} onClick={() => onSignIn(row.login)}>
          {t('xpanelWordpress.signInAs')}
        </Button>
      ),
    },
    {
      id: 'more',
      action: row => (
        <ActionMenu items={[
          { id: 'password', label: t('xpanelWordpress.setPassword'), icon: <KeyRound className="size-4" />, disabled: still, onSelect: () => onTask({ of: 'password', person: row }) },
          { id: 'role', label: t('xpanelWordpress.setRole'), icon: <UserCog className="size-4" />, disabled: still, onSelect: () => onTask({ of: 'role', person: row }) },
          { id: 'delete', label: t('xpanelWordpress.deleteUser'), icon: <Trash2 className="size-4" />, destructive: true, disabled: still || view.users.length < 2, onSelect: () => onTask({ of: 'delete-user', person: row }) },
        ]} />
      ),
    },
  ], [t, still, onSignIn, onTask, view.users.length])

  return (
    <div className="grid gap-4">
      {view.userCount > view.users.length && (
        <ErrorState tone="warn" message={t('xpanelWordpress.firstUsers', { shown: view.users.length })} />
      )}
      <DataTable
        rows={view.users}
        columns={columns}
        rowActions={rowActions}
        getRowId={row => String(row.id)}
        getRowLabel={row => row.login}
        searchable={view.users.length > 10}
        searchPlaceholder={t('xpanelWordpress.searchUsers')}
        searchMatcher={(row, q) => `${row.login} ${row.name} ${row.email}`.toLowerCase().includes(q)}
        toolbarExtra={(
          <Button variant="secondary" size="sm" disabled={still} leadingIcon={<UserPlus className="size-4" />} onClick={() => onTask({ of: 'add-user' })}>
            {t('xpanelWordpress.addUser')}
          </Button>
        )}
      />
    </div>
  )
}

interface TaskDialogProps {
  readonly onClose: () => void
  readonly send: Send
}

function InstallDialog({ part, onClose, send }: TaskDialogProps & { readonly part: Part }) {
  const { t } = useI18n()
  const [slug, setSlug] = useState('')
  const [activate, setActivate] = useState(part === 'plugin')
  // The address of its page at WordPress.org is as good as the name in it.
  const name = slug.trim().toLowerCase().replace(/^https?:\/\/([a-z-]+\.)*wordpress\.org\/(plugins|themes)\//, '').replace(/\/.*$/, '')
  const title = t(part === 'plugin' ? 'xpanelWordpress.addPlugin' : 'xpanelWordpress.addTheme')
  return (
    <FormDialog title={title} submitLabel={t('xpanelWordpress.install')} ready={/^[a-z0-9][a-z0-9_-]*$/.test(name)} onClose={onClose}
      onSubmit={() => send({ action: 'install', part, slug: name, activate }, t('xpanelWordpress.installed'))}>
      <Field label={t('xpanelWordpress.slug')} required hint={t(part === 'plugin' ? 'xpanelWordpress.slugPlugin' : 'xpanelWordpress.slugTheme')}>
        {({ id, describedBy }) => (
          <Input id={id} aria-describedby={describedBy} technicalLtr maxLength={300} value={slug} onChange={e => setSlug(e.target.value)} />
        )}
      </Field>
      <Switch label={t(part === 'plugin' ? 'xpanelWordpress.activateNow' : 'xpanelWordpress.activateThemeNow')} checked={activate} onCheckedChange={setActivate} />
    </FormDialog>
  )
}

function PasswordField({ value, onChange }: { readonly value: string; readonly onChange: (value: string) => void }) {
  const { t } = useI18n()
  return (
    <Field label={t('xpanelWordpress.password')} required hint={t('xpanelWordpress.passwordHint')}>
      {({ id, describedBy }) => (
        <Input id={id} aria-describedby={describedBy} type="password" autoComplete="new-password" technicalLtr minLength={12} maxLength={200}
          value={value} onChange={e => onChange(e.target.value)} onGenerate={onChange} />
      )}
    </Field>
  )
}

function RoleField({ view, value, onChange }: { readonly view: WordPressLook; readonly value: string; readonly onChange: (value: string) => void }) {
  const { t } = useI18n()
  const roleLabel = useRoleLabel()
  return (
    <Field label={t('xpanelWordpress.roleOf')} required>
      {({ id }) => <Select id={id} value={value} onValueChange={onChange} options={view.roles.map(role => ({ value: role, label: roleLabel(role) }))} />}
    </Field>
  )
}

function PersonDialog({ view, onClose, send }: TaskDialogProps & { readonly view: WordPressLook }) {
  const { t } = useI18n()
  const [login, setLogin] = useState('')
  const [email, setEmail] = useState('')
  const [password, setPassword] = useState('')
  const [role, setRole] = useState(view.defaultRole)
  return (
    <FormDialog title={t('xpanelWordpress.addUser')} submitLabel={t('xpanelWordpress.addUser')} onClose={onClose}
      ready={!!login.trim() && email.includes('@') && password.length >= 12}
      onSubmit={() => send({ action: 'create-user', login: login.trim(), email: email.trim(), password, role }, t('xpanelWordpress.userAdded'))}>
      <Field label={t('xpanelWordpress.login')} required hint={t('xpanelWordpress.loginHint')}>
        {({ id, describedBy }) => <Input id={id} aria-describedby={describedBy} technicalLtr autoComplete="off" maxLength={60} value={login} onChange={e => setLogin(e.target.value)} />}
      </Field>
      <Field label={t('xpanelWordpress.email')} required>
        {({ id }) => <Input id={id} type="email" technicalLtr autoComplete="off" maxLength={100} value={email} onChange={e => setEmail(e.target.value)} />}
      </Field>
      <PasswordField value={password} onChange={setPassword} />
      <RoleField view={view} value={role} onChange={setRole} />
    </FormDialog>
  )
}

function PasswordDialog({ person, onClose, send }: TaskDialogProps & { readonly person: Person }) {
  const { t } = useI18n()
  const [password, setPassword] = useState('')
  return (
    <FormDialog title={t('xpanelWordpress.passwordTitle', { login: person.login })} description={t('xpanelWordpress.passwordDesc')}
      submitLabel={t('xpanelWordpress.setPassword')} ready={password.length >= 12} onClose={onClose}
      onSubmit={() => send({ action: 'set-password', id: person.id, password }, t('xpanelWordpress.passwordSet'))}>
      <PasswordField value={password} onChange={setPassword} />
    </FormDialog>
  )
}

function RoleDialog({ view, person, onClose, send }: TaskDialogProps & { readonly view: WordPressLook; readonly person: Person }) {
  const { t } = useI18n()
  const [role, setRole] = useState(person.roles[0] ?? view.defaultRole)
  return (
    <FormDialog title={t('xpanelWordpress.roleTitle', { login: person.login })} submitLabel={t('xpanelWordpress.setRole')} ready={role !== person.roles[0]}
      onClose={onClose} onSubmit={() => send({ action: 'set-role', id: person.id, role }, t('xpanelWordpress.saved'))}>
      <RoleField view={view} value={role} onChange={setRole} />
    </FormDialog>
  )
}

function DeletePersonDialog({ view, person, onClose, send }: TaskDialogProps & { readonly view: WordPressLook; readonly person: Person }) {
  const { t } = useI18n()
  const others = view.users.filter(one => one.id !== person.id)
  const [contentTo, setContentTo] = useState(String((others.find(one => one.roles.includes('administrator')) ?? others[0])?.id ?? ''))
  return (
    <FormDialog title={t('xpanelWordpress.deleteUserTitle', { login: person.login })} description={t('xpanelWordpress.deleteUserDesc')}
      submitLabel={t('xpanelWordpress.deleteUser')} destructive ready={!!contentTo} onClose={onClose}
      onSubmit={() => send({ action: 'delete-user', id: person.id, contentTo: Number(contentTo) }, t('xpanelWordpress.userDeleted'))}>
      <Field label={t('xpanelWordpress.contentTo')} required hint={t('xpanelWordpress.contentToHint')}>
        {({ id }) => (
          <Select id={id} value={contentTo} onValueChange={setContentTo}
            options={others.map(one => ({ value: String(one.id), label: one.login, technical: true }))} />
        )}
      </Field>
    </FormDialog>
  )
}
