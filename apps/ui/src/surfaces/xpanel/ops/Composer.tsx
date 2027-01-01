import { ArrowUpCircle, Download } from 'lucide-react'
import { useState } from 'react'
import { Bdi, Button, Card, CardBody, CardHeader, DataTable, EmptyState, ErrorState, Field, IsolatedText, Select, StatusBadge, Switch, useToast } from '../../../components/index.ts'
import { JobProgress } from '../../../components/ProgressMeter.tsx'
import { TableSkeleton } from '../../../components/Skeleton.tsx'
import { apiGet, apiPost } from '../../../lib/api-client.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { useJobRun } from '../../../lib/jobs.ts'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { formatApiError, TechnicalCode } from './shared.tsx'
import './messages.ts'

interface ComposerView {
  readonly binary: { readonly version: string | null }
  readonly projects: readonly { readonly selector: string; readonly domain: string; readonly phpVersion: string }[]
  readonly selected: null | {
    readonly selector: string
    readonly state: 'read' | 'missing' | 'unavailable'
    readonly directory?: string
    readonly lock: boolean
    readonly vendor: boolean
    readonly lockMatch: boolean
    readonly packages: readonly {
      readonly name: string
      readonly requirement: string | null
      readonly locked: string | null
      readonly installed: string | null
      readonly development: boolean
    }[]
  }
  readonly actions: { readonly install: boolean }
}

const ROUTE = '/api/account/composer'

/** The PHP packages of one site at a time, installed by Composer as the account. */
export function Composer() {
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const [chosen, setChosen] = useState('')
  const [scripts, setScripts] = useState(false)
  const run = useJobRun()
  const [busy, setBusy] = useState(false)
  const { data, error, reload } = useLiveResource(
    async (signal) => {
      const read = (site: string) => apiGet<ComposerView>(site ? `${ROUTE}?domainId=${encodeURIComponent(site)}` : ROUTE, { signal })
      const view = await read(chosen)
      const first = view.projects[0]
      return view.selected || !first ? view : read(first.selector)
    },
    { deps: [chosen], topics: ['state', 'job'] },
  )
  const c = (key: string, values?: Record<string, string>) => translate(locale, `xpanelOps.composer.${key}`, values)
  if (error) return <ErrorState message={formatApiError(error, t('states.errorDefaultBody')).message} onRetry={() => void reload()} />
  if (!data) return <TableSkeleton rows={6} columns={4} />
  const project = data.selected
  if (!project) return <EmptyState title={c('noPhpSites')} description={c('addPhpSite')} />

  const start = async (action: 'install' | 'update') => {
    setBusy(true)
    try {
      const answer = await apiPost(ROUTE, { action, domainId: project.selector, phpVersion: null, mirror: null, scripts })
      // The progress view shows a failed run with its reason.
      await run.follow(Promise.resolve(answer)).catch(() => {})
    } catch (err) {
      pushToast({ tone: 'bad', title: formatApiError(err, t('states.errorDefaultBody')).message })
    } finally {
      setBusy(false)
      void reload()
    }
  }
  const ready = data.actions.install && project.state === 'read' && !busy

  return (
    <div className="space-y-6">
      <Card>
        <CardHeader
          title={c('title')}
          subtitle={project.directory && <Bdi className="font-mono text-[12px]">{project.directory}</Bdi>}
          actions={project.state === 'read' && (
            <StatusBadge
              tone={project.lockMatch ? 'ok' : 'warn'}
              label={project.lockMatch ? c('installedAsLocked') : project.vendor ? c('differsFromLock') : c('notInstalledYet')}
            />
          )}
        />
        <CardBody className="space-y-4">
          <div className="grid grid-cols-1 items-start gap-4 @min-[50rem]/page:grid-cols-2">
            <Field label={c('site')}>
              {({ id }) => (
                <Select
                  id={id}
                  value={project.selector}
                  onValueChange={setChosen}
                  options={data.projects.map(p => ({ value: p.selector, label: `${p.domain} (PHP ${p.phpVersion})`, technical: true }))}
                />
              )}
            </Field>
            <Switch label={c('scripts')} description={c('scriptsHint')} checked={scripts} onCheckedChange={setScripts} />
          </div>
          <div className="flex flex-wrap gap-2">
            <Button variant="primary" loading={busy} disabled={!ready} leadingIcon={<Download className="size-4" />} onClick={() => void start('install')}>{c('install')}</Button>
            <Button disabled={!ready} leadingIcon={<ArrowUpCircle className="size-4" />} onClick={() => void start('update')}>{c('update')}</Button>
          </div>
          {!data.binary.version && <p role="note" className="text-sm text-muted">{c('composerMissing')}</p>}
        </CardBody>
      </Card>
      {run.job && <JobProgress job={run.job} />}
      {project.state === 'read' ? (
        <DataTable
          rows={project.packages}
          getRowId={r => r.name}
          getRowLabel={r => r.name}
          searchable={project.packages.length > 9}
          emptyTitle={c('noPackages')}
          columns={[
            {
              id: 'name',
              header: translate(locale, 'xpanelOps.software.package'),
              mobileRole: 'primary',
              sortValue: r => r.name,
              cell: r => (
                <div className="flex flex-wrap items-center gap-2">
                  <TechnicalCode>{r.name}</TechnicalCode>
                  {r.development && <StatusBadge tone="neutral" label={c('development')} />}
                </div>
              ),
            },
            { id: 'requirement', header: c('allowed'), mobileRole: 'secondary', cell: r => r.requirement ? <TechnicalCode>{r.requirement}</TechnicalCode> : '—' },
            { id: 'locked', header: c('locked'), cell: r => r.locked ? <TechnicalCode>{r.locked}</TechnicalCode> : '—' },
            { id: 'installed', header: c('installed'), mobileRole: 'metric', cell: r => r.installed ? <TechnicalCode>{r.installed}</TechnicalCode> : '—' },
          ]}
        />
      ) : (
        <EmptyState
          title={project.state === 'missing' ? c('noProject') : c('projectUnread')}
          description={<IsolatedText text={project.state === 'missing' ? c('putManifest') : c('checkManifest')} tokens={['composer.json']} />}
        />
      )}
    </div>
  )
}
