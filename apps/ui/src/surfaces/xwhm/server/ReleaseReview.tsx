import { Bdi, Card, CardBody, CardHeader, DataTable, ErrorState, Skeleton, StatusBadge, type StatusTone } from '../../../components/index.ts'
import { apiGet } from '../../../lib/api-client.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { bi, extractErrorInfo, formatCount, formatTimestamp } from './shared.tsx'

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
      <CardBody className="space-y-6">
        {data.entries.map(entry => (
          <section key={entry.version} className="grid gap-2">
            <h3 className="flex flex-wrap items-center gap-2 font-semibold text-text">
              <Bdi className="font-mono">{entry.version}</Bdi>
              {entry.version === installed && <StatusBadge tone="ok" label={bi(locale, 'Installed', 'المثبّت')} />}
            </h3>
            {/* Release notes are published in English. */}
            <ul dir="ltr" lang="en" className="list-disc ps-5 text-[14px] text-text-2 grid gap-2">
              {entry.notes.map(note => <li key={note}>{note}</li>)}
            </ul>
          </section>
        ))}
      </CardBody>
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
    not_run: { tone: 'neutral', label: bi(locale, 'Checked for the first time tonight', 'يُفحص لأول مرة الليلة') },
    clean: { tone: 'ok', label: bi(locale, 'Every file matches the release', 'كل الملفات مطابقة للإصدار') },
    modified: { tone: 'bad', label: bi(locale, 'Some files differ from the release', 'بعض الملفات مختلفة عن الإصدار') },
    unavailable: { tone: 'warn', label: bi(locale, 'The release manifest could not be read', 'تعذّرت قراءة بيان الإصدار') },
  }
  const built: Record<SourceBuilds['modules'][number]['state'], { tone: StatusTone; label: string }> = {
    current: { tone: 'ok', label: bi(locale, 'Matches the package', 'مطابقة للحزمة') },
    stale: { tone: 'warn', label: bi(locale, 'Waits for a rebuild', 'تنتظر إعادة البناء') },
    rebuilding: { tone: 'info', label: bi(locale, 'Rebuilding', 'يُعاد بناؤها') },
    rebuild_failed: { tone: 'bad', label: bi(locale, 'The rebuild failed', 'فشلت إعادة البناء') },
  }
  const changed = [
    ...(check.modified ?? []).map(path => ({ path, kind: bi(locale, 'Changed', 'متغيّر') })),
    ...(check.missing ?? []).map(path => ({ path, kind: bi(locale, 'Missing', 'مفقود') })),
  ]
  return (
    <div className="space-y-6">
      <Card>
        <CardHeader
          title={bi(locale, 'Files of the installed release', 'ملفات الإصدار المثبّت')}
          subtitle={bi(locale, 'The server compares them with the signed manifest every night.', 'يقارنها الخادم بالبيان الموقّع كل ليلة.')}
        />
        <CardBody className="space-y-4">
          <div className="flex flex-wrap items-center gap-2 text-[14px] text-text-2">
            <StatusBadge {...states[check.state]} />
            {check.checked !== undefined && check.state !== 'unavailable' && <span>{bi(locale, 'Files checked:', 'الملفات المفحوصة:')} {formatCount(check.checked, locale)}</span>}
            {check.at && <Bdi>{formatTimestamp(check.at, locale)}</Bdi>}
            {check.release && <span>{bi(locale, 'Release:', 'الإصدار:')} <Bdi className="font-mono">{check.release}</Bdi></span>}
          </div>
          {changed.length > 0 && (
            <DataTable
              rows={changed}
              getRowId={(row) => row.path}
              getRowLabel={(row) => row.path}
              columns={[
                { id: 'path', header: bi(locale, 'File', 'الملف'), mobileRole: 'primary', cell: (row) => <Bdi className="font-mono text-[13px] wrap-anywhere">{row.path}</Bdi> },
                { id: 'kind', header: t('common.status'), mobileRole: 'metric', cell: (row) => <StatusBadge tone="bad" label={row.kind} /> },
              ]}
            />
          )}
        </CardBody>
      </Card>
      <DataTable
        rows={builds.modules}
        getRowId={(row) => row.id}
        getRowLabel={(row) => row.id}
        emptyTitle={bi(locale, 'No modules were built on this server', 'لم تُبنَ أي وحدات على هذا الخادم')}
        emptyDescription={bi(locale, 'On this system the modules come from its packages.', 'تأتي الوحدات على هذا النظام من حزمه.')}
        columns={[
          { id: 'id', header: bi(locale, 'Module built here', 'وحدة بُنيت هنا'), mobileRole: 'primary', cell: (row) => <Bdi className="font-mono font-medium text-text">{row.id}</Bdi> },
          { id: 'package', header: bi(locale, 'Built for', 'بُنيت لـ'), mobileRole: 'secondary', cell: (row) => <Bdi className="font-mono text-[13px]">{row.package === null ? '—' : `${row.package} ${row.builtAgainst ?? ''}`}</Bdi> },
          { id: 'installed', header: bi(locale, 'Installed package', 'الحزمة المثبّتة'), cell: (row) => <Bdi className="font-mono text-[13px]">{row.installed ?? '—'}</Bdi> },
          { id: 'state', header: t('common.status'), mobileRole: 'metric', cell: (row) => <StatusBadge {...built[row.state]} /> },
        ]}
      />
    </div>
  )
}
