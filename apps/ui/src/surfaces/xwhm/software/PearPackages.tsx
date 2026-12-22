import { ArrowUpCircle, Download, Search, Trash2 } from 'lucide-react'
import { useState } from 'react'
import { ActionMenu, Bdi, Button, ConfirmDialog, DataTable, EmptyState, ErrorState, Form, Input, Select, Skeleton, StatusBadge, useToast } from '../../../components/index.ts'
import { apiGet, apiPost } from '../../../lib/api-client.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { extractErrorInfo } from '../server/shared.tsx'
import { JobProgress } from '../../../components/ProgressMeter.tsx'
import { useJobRun } from '../../../lib/jobs.ts'
import './messages.ts'

interface PearView {
  readonly version: string | null
  readonly versions: readonly string[]
  readonly state: 'read' | 'not_installed' | 'unavailable'
  readonly requiredPackage?: string
  readonly packages: readonly PearPackage[]
}

interface PearPackage {
  readonly name: string
  readonly version: string
  readonly state?: string
  readonly summary?: string
}

type Operation = 'setup' | 'install' | 'upgrade' | 'uninstall'

const BASE = '/api/server/services/pear'

/** PEAR packages every account can use, for one PHP version at a time. */
export function PearPackages() {
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const [chosen, setChosen] = useState('')
  const { data, error, reload } = useLiveResource(
    (signal) => apiGet<PearView>(chosen ? `${BASE}?version=${chosen}` : BASE, { signal }),
    { deps: [chosen, locale], topics: ['state', 'job'] },
  )
  const [term, setTerm] = useState('')
  const [results, setResults] = useState<readonly PearPackage[] | null>(null)
  const [busy, setBusy] = useState(false)
  const run = useJobRun()
  const [removing, setRemoving] = useState<string | null>(null)
  if (error) return <ErrorState message={extractErrorInfo(error, locale).message} onRetry={() => void reload()} />
  if (!data) return <Skeleton heightClass="h-60" />
  const { version } = data
  if (!version) {
    return <EmptyState title={translate(locale, 'xwhmSoftware.pearPackages.noPhpVersionInstalled')} />
  }

  const start = async (operation: Operation, name?: string) => {
    setBusy(true)
    try {
      const answer = await apiPost<{ readonly job: { readonly id: string } }>(`${BASE}/change`, { version, operation, name })
      void run.follow(Promise.resolve(answer)).catch(() => {}).finally(() => void reload())
      setResults(null)
    } catch (err) {
      pushToast({ tone: 'bad', title: translate(locale, 'xwhmSoftware.pearPackages.pearNotChanged'), description: extractErrorInfo(err, locale).message })
    } finally {
      setBusy(false)
    }
  }
  const search = async () => {
    setBusy(true)
    try {
      setResults((await apiPost<{ results: PearPackage[] }>(`${BASE}/search`, { version, name: term.trim() })).results)
    } catch (err) {
      pushToast({ tone: 'bad', title: translate(locale, 'xwhmSoftware.pearPackages.searchFailed'), description: extractErrorInfo(err, locale).message })
    } finally {
      setBusy(false)
    }
  }
  const have = new Set(data.packages.map(row => row.name.toLowerCase()))

  return (
    <div className="space-y-4">
      <div className="flex flex-wrap items-center gap-2">
        <Select
          ariaLabel={translate(locale, 'xwhmSoftware.common.phpVersion')}
          className="w-36"
          value={version}
          onValueChange={(next) => { setChosen(next); setResults(null) }}
          options={data.versions.map(value => ({ value, label: `PHP ${value}`, technical: true }))}
        />
        {data.state === 'read' && (
          <Form className="flex flex-wrap items-center gap-2" onSubmit={(event) => { event.preventDefault(); void search() }}>
            <Input
              className="w-64"
              aria-label={translate(locale, 'xwhmSoftware.pearPackages.packageNamePearChannel')}
              placeholder="Mail_Mime"
              technicalLtr
              value={term}
              onChange={(event) => setTerm(event.target.value)}
            />
            <Button type="submit" leadingIcon={<Search className="size-4" />} loading={busy} disabled={!term.trim()}>{t('common.search')}</Button>
          </Form>
        )}
      </div>
      {run.job && <JobProgress job={run.job} />}

      {results && (
        <DataTable
          rows={results}
          getRowId={(row) => row.name}
          getRowLabel={(row) => row.name}
          emptyTitle={translate(locale, 'xwhmSoftware.pearPackages.noPackageMatches')}
          columns={[
            { id: 'name', header: translate(locale, 'xwhmSoftware.pearPackages.searchResult'), mobileRole: 'primary', cell: (row) => <div><Bdi className="font-mono font-medium text-text">{row.name}</Bdi><div className="text-[12px] text-text-2" dir="ltr">{row.summary}</div></div> },
            { id: 'version', header: translate(locale, 'xwhmSoftware.common.version'), mobileRole: 'secondary', cell: (row) => <Bdi className="font-mono">{row.version}</Bdi> },
            {
              id: 'actions', header: t('common.actions'), align: 'end', mobileRole: 'actions',
              cell: (row) => have.has(row.name.toLowerCase())
                ? <StatusBadge tone="ok" label={translate(locale, 'xwhmSoftware.pearPackages.installed')} />
                : <Button size="sm" variant="primary" disabled={busy} leadingIcon={<Download className="size-4" />} onClick={() => void start('install', row.name)}>{translate(locale, 'xwhmSoftware.common.install')}</Button>,
            },
          ]}
        />
      )}

      {data.state === 'not_installed' ? (
        <EmptyState
          title={translate(locale, 'xwhmSoftware.pearPackages.pearNotInstalledPhpVersion', { version })}
          description={data.requiredPackage && translate(locale, 'xwhmSoftware.pearPackages.serverInstallsPackageRequiredpackage', { requiredPackage: data.requiredPackage })}
          action={<Button variant="primary" loading={busy} leadingIcon={<Download className="size-4" />} onClick={() => void start('setup')}>{translate(locale, 'xwhmSoftware.pearPackages.installPear')}</Button>}
        />
      ) : data.state === 'unavailable' ? (
        <ErrorState message={translate(locale, 'xwhmSoftware.pearPackages.pearPackagesPhpVersionCould')} onRetry={() => void reload()} />
      ) : (
        <DataTable
          rows={data.packages}
          getRowId={(row) => row.name}
          getRowLabel={(row) => row.name}
          searchable
          emptyTitle={translate(locale, 'xwhmSoftware.pearPackages.noPearPackages')}
          columns={[
            { id: 'name', header: translate(locale, 'xwhmSoftware.pearPackages.installedPackage'), mobileRole: 'primary', sortValue: (row) => row.name, cell: (row) => <Bdi className="font-mono font-medium text-text">{row.name}</Bdi> },
            { id: 'version', header: translate(locale, 'xwhmSoftware.common.version'), mobileRole: 'secondary', cell: (row) => <Bdi className="font-mono">{row.version}</Bdi> },
            {
              id: 'actions', header: t('common.actions'), align: 'end', mobileRole: 'actions',
              cell: (row) => (
                <ActionMenu
                  label={`${t('common.actions')}: ${row.name}`}
                  items={[
                    { id: 'upgrade', label: translate(locale, 'xwhmSoftware.pearPackages.upgrade'), icon: <ArrowUpCircle className="size-4" />, disabled: busy, onSelect: () => void start('upgrade', row.name) },
                    { id: 'delete', label: t('common.delete'), icon: <Trash2 className="size-4" />, destructive: true, disabled: busy, onSelect: () => setRemoving(row.name) },
                  ]}
                />
              ),
            },
          ]}
        />
      )}
      <ConfirmDialog
        reversible
        open={removing !== null}
        onOpenChange={(next) => { if (!next) setRemoving(null) }}
        title={translate(locale, 'xwhmSoftware.pearPackages.removePearPackage')}
        description={translate(locale, 'xwhmSoftware.pearPackages.sitesLoadServerLibraryStop')}
        targetLabel={removing ?? ''}
        confirmLabel={t('common.delete')}
        destructive
        onConfirm={async () => { if (removing) await start('uninstall', removing) }}
      />
    </div>
  )
}
