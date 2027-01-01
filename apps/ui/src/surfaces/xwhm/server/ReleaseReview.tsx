import { Bdi, Card, CardBody, CardHeader, DataTable, ErrorState, ScrollRegion, Skeleton, StatusBadge, type StatusTone } from '../../../components/index.ts'
import { apiGet } from '../../../lib/api-client.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { extractErrorInfo, formatCount, formatTimestamp } from './shared.tsx'
import { SystemFiles } from './SystemFiles.tsx'
import './messages.ts'

interface ChangeLogView {
  readonly entries: readonly { readonly version: string; readonly notes: readonly string[] }[]
}

/** What each release of the panel changed. */
export function ChangeLog({ installed }: { readonly installed: string | undefined }) {
  const { locale } = useI18n()
  const { data, error, reload } = useLiveResource(
    (signal) => apiGet<ChangeLogView>('/api/server/services/change-log', { signal }),
    { deps: [locale], topics: ['job'] },
  )
  if (error) return <ErrorState message={extractErrorInfo(error, locale).message} onRetry={() => void reload()} />
  if (!data) return <Skeleton heightClass="h-60" />
  return (
    <Card>
      <ScrollRegion label={translate(locale, 'xwhmServer.upgrade.changeLog')}>
        <div className="space-y-6">
          {data.entries.map(entry => (
            <section key={entry.version} className="grid gap-2">
              <h3 className="flex flex-wrap items-center gap-2 font-semibold text-text">
                <Bdi className="font-mono">{entry.version}</Bdi>
                {entry.version === installed && <StatusBadge tone="ok" label={translate(locale, 'xwhmServer.releaseReview.installed')} />}
              </h3>
              {/* Release notes are published in English. */}
              <ul dir="ltr" lang="en" className="list-disc ps-5 text-[14px] text-text-2 grid gap-2">
                {entry.notes.map(note => <li key={note}>{note}</li>)}
              </ul>
            </section>
          ))}
        </div>
      </ScrollRegion>
    </Card>
  )
}

interface PackageCheck {
  readonly state: 'not_run' | 'clean' | 'modified' | 'unavailable'
  readonly at?: string
  readonly release?: string | null
  readonly checked?: number
  readonly modified?: readonly string[]
  readonly missing?: readonly string[]
}

interface SourceBuilds {
  readonly modules: readonly {
    readonly id: string
    readonly package: string | null
    readonly state: 'current' | 'stale' | 'rebuilding' | 'rebuild_failed'
    readonly builtAgainst: string | null
    readonly installed: string | null
    readonly failedAt: string | null
  }[]
}

/** The files of the installed release against its manifest, and the modules built on this server. */
export function InstalledFiles() {
  const { locale, t } = useI18n()
  const { data, error, reload } = useLiveResource(
    async (signal) => {
      const [check, builds] = await Promise.all([
        apiGet<PackageCheck>('/api/server/services/package-check', { signal }),
        apiGet<SourceBuilds>('/api/server/services/source-builds', { signal }),
      ])
      return { check, builds }
    },
    { deps: [locale], topics: ['job', 'host:services'] },
  )
  if (error) return <ErrorState message={extractErrorInfo(error, locale).message} onRetry={() => void reload()} />
  if (!data) return <Skeleton heightClass="h-60" />
  const { check, builds } = data
  const states: Record<PackageCheck['state'], { tone: StatusTone; label: string }> = {
    not_run: { tone: 'neutral', label: translate(locale, 'xwhmServer.releaseReview.releaseCheckedTonight') },
    clean: { tone: 'ok', label: translate(locale, 'xwhmServer.releaseReview.everyFileMatchesRelease') },
    modified: { tone: 'bad', label: translate(locale, 'xwhmServer.releaseReview.someFilesDifferRelease') },
    unavailable: { tone: 'warn', label: translate(locale, 'xwhmServer.releaseReview.releaseManifestCouldNotRead') },
  }
  const built: Record<SourceBuilds['modules'][number]['state'], { tone: StatusTone; label: string }> = {
    current: { tone: 'ok', label: translate(locale, 'xwhmServer.releaseReview.matchesPackage') },
    stale: { tone: 'warn', label: translate(locale, 'xwhmServer.releaseReview.waitsRebuild') },
    rebuilding: { tone: 'info', label: translate(locale, 'xwhmServer.releaseReview.rebuilding') },
    rebuild_failed: { tone: 'bad', label: translate(locale, 'xwhmServer.releaseReview.rebuildFailed') },
  }
  const changed = [
    ...(check.modified ?? []).map(path => ({ path, kind: translate(locale, 'xwhmServer.releaseReview.changed') })),
    ...(check.missing ?? []).map(path => ({ path, kind: translate(locale, 'xwhmServer.releaseReview.missing') })),
  ]
  return (
    <div className="space-y-6">
      <Card>
        <CardHeader
          title={translate(locale, 'xwhmServer.releaseReview.filesInstalledRelease')}
          subtitle={translate(locale, 'xwhmServer.releaseReview.serverComparesThemSignedManifest')}
        />
        <CardBody className="space-y-4">
          <div className="flex flex-wrap items-center gap-x-6 gap-y-2 text-[14px] text-text-2">
            <StatusBadge {...states[check.state]} />
            {check.checked !== undefined && check.state !== 'unavailable' && <span>{translate(locale, 'xwhmServer.releaseReview.filesChecked')} {formatCount(check.checked, locale)}</span>}
            {check.at && <Bdi>{formatTimestamp(check.at, locale)}</Bdi>}
            {check.release && <span>{translate(locale, 'xwhmServer.releaseReview.release')} <Bdi className="font-mono">{check.release}</Bdi></span>}
          </div>
          {changed.length > 0 && (
            <DataTable
              rows={changed}
              getRowId={(row) => row.path}
              getRowLabel={(row) => row.path}
              columns={[
                { id: 'path', header: translate(locale, 'xwhmServer.common.file'), mobileRole: 'primary', cell: (row) => <Bdi className="font-mono text-[13px] wrap-anywhere">{row.path}</Bdi> },
                { id: 'kind', header: t('common.status'), mobileRole: 'metric', cell: (row) => <StatusBadge tone="bad" label={row.kind} /> },
              ]}
            />
          )}
        </CardBody>
      </Card>
      <SystemFiles />
      <DataTable
        rows={builds.modules}
        getRowId={(row) => row.id}
        getRowLabel={(row) => row.id}
        emptyTitle={translate(locale, 'xwhmServer.releaseReview.noModulesBuiltServer')}
        emptyDescription={translate(locale, 'xwhmServer.releaseReview.systemModulesComePackages')}
        columns={[
          { id: 'id', header: translate(locale, 'xwhmServer.releaseReview.moduleBuiltHere'), mobileRole: 'primary', cell: (row) => <Bdi className="font-mono font-medium text-text">{row.id}</Bdi> },
          { id: 'package', header: translate(locale, 'xwhmServer.releaseReview.built'), mobileRole: 'secondary', cell: (row) => <Bdi className="font-mono text-[13px]">{row.package === null ? '—' : `${row.package} ${row.builtAgainst ?? ''}`}</Bdi> },
          { id: 'installed', header: translate(locale, 'xwhmServer.releaseReview.installedPackage'), cell: (row) => <Bdi className="font-mono text-[13px]">{row.installed ?? '—'}</Bdi> },
          { id: 'state', header: t('common.status'), mobileRole: 'metric', cell: (row) => <StatusBadge {...built[row.state]} /> },
        ]}
      />
    </div>
  )
}
