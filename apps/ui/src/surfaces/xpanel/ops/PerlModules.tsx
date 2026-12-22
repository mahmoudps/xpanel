import { Download, RefreshCw, Trash2 } from 'lucide-react'
import { useEffect, useState, type FormEvent } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Form } from '../../../components/Form.tsx'
import { Card, CardBody, CardHeader } from '../../../components/Card.tsx'
import { CodeBlock } from '../../../components/CodeBlock.tsx'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { DataTable, type DataTableColumn, type RowAction } from '../../../components/DataTable.tsx'
import { Dialog } from '../../../components/Dialog.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Field } from '../../../components/Field.tsx'
import { Input } from '../../../components/Input.tsx'
import { TableSkeleton } from '../../../components/Skeleton.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { apiGet, apiPost } from '../../../lib/api-client.ts'
import { toAsciiDigits } from '../../../lib/formatters.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { formatApiError, TechnicalCode } from './shared.tsx'
import './messages.ts'

interface PerlView {
  readonly library: string
  readonly useLine: string
  readonly engine: boolean
  readonly job: 'running' | 'failed' | 'none' | null
  readonly modules: readonly { readonly name: string; readonly version: string }[]
}

interface CpanModule {
  readonly name: string
  readonly version: string | null
  readonly description: string
}

type PerlAction = 'install' | 'reinstall' | 'uninstall'

const ROUTE = '/api/account/perl-modules'

/** CPAN modules in the account's own library; each change runs in the background as the account. */
export function PerlModules() {
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const { data, error: loadError, reload } = useLiveResource(signal => apiGet<PerlView>(ROUTE, { signal }))
  useEffect(() => {
    if (data?.job !== 'running') return
    const timer = window.setInterval(() => void reload(), 3000)
    return () => window.clearInterval(timer)
  }, [data?.job, reload])
  const [query, setQuery] = useState('')
  const [found, setFound] = useState<readonly CpanModule[] | null>(null)
  const [busy, setBusy] = useState<string | null>(null)
  const [removing, setRemoving] = useState<string | null>(null)
  const [log, setLog] = useState<readonly string[] | null>(null)
  const message = (err: unknown) => formatApiError(err, t('states.errorDefaultBody')).message

  const run = async (action: PerlAction, module: string) => {
    await apiPost(ROUTE, { action, module })
    await reload()
    pushToast({ tone: 'info', title: translate(locale, 'xpanelOps.perlModules.startedBackground'), description: module })
  }
  const start = async (key: string, task: () => Promise<void>) => {
    if (busy) return
    setBusy(key)
    try {
      await task()
    } catch (err) {
      pushToast({ tone: 'bad', title: message(err) })
    } finally {
      setBusy(null)
    }
  }

  if (!data) {
    return loadError
      ? <ErrorState message={message(loadError)} onRetry={() => void reload()} />
      : <TableSkeleton rows={4} columns={3} />
  }

  const locked = !data.engine || data.job === 'running' || busy !== null
  const installed = new Set(data.modules.map(module => module.name))
  const foundColumns: readonly DataTableColumn<CpanModule>[] = [
    {
      id: 'name',
      header: translate(locale, 'xpanelOps.perlModules.availableModule'),
      mobileRole: 'primary',
      cell: row => (
        <div className="min-w-0">
          <TechnicalCode>{row.name}</TechnicalCode>
          {row.description && <div className="text-[13px] text-muted" dir="auto">{row.description}</div>}
        </div>
      ),
    },
    { id: 'version', header: translate(locale, 'xpanelOps.common.version'), mobileRole: 'metric', cell: row => <Bdi>{row.version ?? '—'}</Bdi> },
  ]

  const foundActions: readonly RowAction<CpanModule>[] = [
    {
      id: 'install',
      action: row => installed.has(row.name)
        ? <StatusBadge tone="ok" label={translate(locale, 'xpanelOps.perlModules.installed')} />
        : <Button size="sm" variant="primary" disabled={locked} loading={busy === row.name} leadingIcon={<Download className="size-4" />} onClick={() => void start(row.name, () => run('install', row.name))}>{translate(locale, 'xpanelOps.common.install')}</Button>,
    },
  ]
  const installedColumns: readonly DataTableColumn<PerlView['modules'][number]>[] = [
    { id: 'name', header: translate(locale, 'xpanelOps.perlModules.module'), mobileRole: 'primary', sortValue: row => row.name, cell: row => <TechnicalCode>{row.name}</TechnicalCode> },
    { id: 'version', header: translate(locale, 'xpanelOps.common.version'), mobileRole: 'metric', cell: row => <Bdi>{toAsciiDigits(row.version || '—')}</Bdi> },
  ]

  const installedActions: readonly RowAction<PerlView['modules'][number]>[] = [
    {
      id: 'update',
      action: row => <Button size="sm" variant="secondary" disabled={locked} loading={busy === row.name} onClick={() => void start(row.name, () => run('install', row.name))}>{translate(locale, 'xpanelOps.common.update')}</Button>,
    },
    {
      id: 'reinstall',
      action: row => <Button size="sm" variant="secondary" iconOnly disabled={locked} aria-label={`${translate(locale, 'xpanelOps.perlModules.reinstall')} ${row.name}`} onClick={() => void start(row.name, () => run('reinstall', row.name))}><RefreshCw className="size-4" aria-hidden="true" /></Button>,
    },
    {
      id: 'delete',
      action: row => <Button size="sm" variant="danger" iconOnly disabled={locked} aria-label={`${t('common.delete')} ${row.name}`} onClick={() => setRemoving(row.name)}><Trash2 className="size-4" aria-hidden="true" /></Button>,
    },
  ]

  return (
    <div className="space-y-6">
      {!data.engine && (
        <ErrorState tone="warn" title={t('common.unavailable')} message={translate(locale, 'xpanelOps.perlModules.cpanClientCpanminusMakeNot')} />
      )}
      <Card>
        <CardHeader
          title={translate(locale, 'xpanelOps.perlModules.moduleLibrary')}
          actions={
            <div className="flex items-center gap-2">
              {data.job === 'running' && <StatusBadge tone="info" label={translate(locale, 'xpanelOps.perlModules.running')} />}
              {data.job === 'failed' && <StatusBadge tone="bad" label={translate(locale, 'xpanelOps.perlModules.lastOperationFailed')} />}
              <Button size="sm" variant="secondary" loading={busy === 'log'} onClick={() => void start('log', async () => setLog((await apiGet<{ lines: string[] }>(`${ROUTE}/log`)).lines))}>{translate(locale, 'xpanelOps.perlModules.operationLog')}</Button>
            </div>
          }
        />
        <CardBody className="grid grid-cols-1 items-start gap-x-6 gap-y-4 @min-[50rem]/page:grid-cols-2">
          <CodeBlock title={translate(locale, 'xpanelOps.perlModules.addScripts')} language="Perl" code={data.useLine} />
          <Form
            className="flex flex-wrap items-end gap-4"
            onSubmit={(event: FormEvent) => {
              event.preventDefault()
              if (query.trim()) void start('search', async () => setFound((await apiGet<{ modules: CpanModule[] }>(`${ROUTE}/search?q=${encodeURIComponent(query.trim())}`)).modules))
            }}
          >
            <div className="min-w-[220px] flex-1">
              <Field label={translate(locale, 'xpanelOps.perlModules.searchCpan')}>
                {({ id }) => <Input id={id} technicalLtr maxLength={100} placeholder="JSON::Tiny" value={query} onChange={event => setQuery(event.target.value)} />}
              </Field>
            </div>
            <Button type="submit" variant="primary" loading={busy === 'search'}>{t('common.search')}</Button>
          </Form>
        </CardBody>
      </Card>
      {found && (
        <DataTable
          rows={found}
          columns={foundColumns}
          rowActions={foundActions}
          getRowId={row => row.name}
          getRowLabel={row => row.name}
          emptyTitle={translate(locale, 'xpanelOps.perlModules.noModulesMatchSearch')}
          emptyDescription={translate(locale, 'xpanelOps.perlModules.tryAnotherWordFullModule')}
        />
      )}
      <DataTable
        rows={data.modules}
        columns={installedColumns}
        rowActions={installedActions}
        getRowId={row => row.name}
        getRowLabel={row => row.name}
        emptyTitle={translate(locale, 'xpanelOps.perlModules.noPerlModulesInstalled')}
        emptyDescription={translate(locale, 'xpanelOps.perlModules.searchCpanInstallModuleProgram')}
      />
      <ConfirmDialog
        reversible
        open={removing !== null}
        onOpenChange={(open) => { if (!open) setRemoving(null) }}
        title={translate(locale, 'xpanelOps.perlModules.removeModule')}
        description={translate(locale, 'xpanelOps.perlModules.scriptsUseModuleStopWorking')}
        targetLabel={removing ?? ''}
        destructive
        onConfirm={async () => { if (removing) await run('uninstall', removing) }}
      />
      <Dialog open={log !== null} onOpenChange={(open) => { if (!open) setLog(null) }} title={translate(locale, 'xpanelOps.perlModules.operationLog')}>
        <CodeBlock title="cpanm" language="log" code={log?.join('\n') || translate(locale, 'xpanelOps.perlModules.logEmpty')} />
      </Dialog>
    </div>
  )
}
