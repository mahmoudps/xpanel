import { useState } from 'react'
import { Bdi, Button, Card, CardBody, CardHeader, DataTable, ErrorState, Skeleton, StatusBadge, useToast, type StatusTone } from '../../../components/index.ts'
import { apiGet, apiPost } from '../../../lib/api-client.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { extractErrorInfo, formatTimestamp } from './shared.tsx'
import './messages.ts'

interface ChangedFile {
  readonly path: string
  readonly what: readonly string[]
  /** A settings file, which is there to be changed. */
  readonly settings: boolean
  readonly since: string
}

interface SystemFilesView {
  readonly state: 'not_run' | 'clean' | 'differs' | 'unavailable'
  readonly tool: string
  readonly at?: string
  readonly reason?: string | null
  readonly files?: readonly ChangedFile[]
  /** What is new since the run before. */
  readonly changed?: readonly string[]
  readonly cut?: boolean
}

/** The files the system's packages brought, against what the package manager recorded of them. */
export function SystemFiles() {
  const { locale } = useI18n()
  const { pushToast } = useToast()
  const [starting, setStarting] = useState(false)
  const { data, error, reload } = useLiveResource(
    signal => apiGet<SystemFilesView>('/api/server/services/system-files', { signal }),
    { deps: [locale], topics: ['job', 'host:services'] },
  )
  if (error) return <ErrorState message={extractErrorInfo(error, locale).message} onRetry={() => void reload()} />
  if (!data) return <Skeleton heightClass="h-60" />
  const states: Record<SystemFilesView['state'], { readonly tone: StatusTone; readonly label: string }> = {
    not_run: { tone: 'neutral', label: translate(locale, 'xwhmServer.systemFiles.notRun') },
    clean: { tone: 'ok', label: translate(locale, 'xwhmServer.systemFiles.clean') },
    differs: { tone: 'warn', label: translate(locale, 'xwhmServer.systemFiles.differs') },
    unavailable: { tone: 'warn', label: translate(locale, 'xwhmServer.systemFiles.unavailable') },
  }
  const what: Readonly<Record<string, string>> = {
    missing: translate(locale, 'xwhmServer.systemFiles.whatMissing'),
    content: translate(locale, 'xwhmServer.systemFiles.whatContent'),
    permissions: translate(locale, 'xwhmServer.systemFiles.whatPermissions'),
    owner: translate(locale, 'xwhmServer.systemFiles.whatOwner'),
    link: translate(locale, 'xwhmServer.systemFiles.whatLink'),
    device: translate(locale, 'xwhmServer.systemFiles.whatDevice'),
    capabilities: translate(locale, 'xwhmServer.systemFiles.whatCapabilities'),
  }
  const fresh = new Set(data.changed)
  const files = data.files ?? []
  const programs = files.filter(file => !file.settings)
    .toSorted((a, b) => Number(fresh.has(b.path)) - Number(fresh.has(a.path)) || a.path.localeCompare(b.path))
  const settings = files.length - programs.length
  const list = new Intl.ListFormat(locale)
  const run = async () => {
    setStarting(true)
    try {
      await apiPost('/api/server/services/system-files/run', {})
      pushToast({ tone: 'ok', title: translate(locale, 'xwhmServer.systemFiles.started') })
    } catch (err) {
      const { message, unknownOutcome } = extractErrorInfo(err, locale)
      pushToast({ tone: unknownOutcome ? 'warn' : 'bad', title: translate(locale, 'xwhmServer.systemFiles.notStarted'), description: message })
    } finally {
      setStarting(false)
    }
  }
  return (
    <Card>
      <CardHeader
        title={translate(locale, 'xwhmServer.systemFiles.title')}
        subtitle={translate(locale, 'xwhmServer.systemFiles.subtitle')}
        actions={<Button variant="secondary" size="sm" loading={starting} onClick={() => void run()}>{translate(locale, 'xwhmServer.systemFiles.checkNow')}</Button>}
      />
      <CardBody className="space-y-4">
        <div className="flex flex-wrap items-center gap-x-6 gap-y-2 text-[14px] text-text-2">
          <StatusBadge {...states[data.state]} />
          {data.at && <Bdi>{formatTimestamp(data.at, locale)}</Bdi>}
          <Bdi className="font-mono">{data.tool}</Bdi>
        </div>
        {data.reason && <p className="text-[14px] leading-(--ds-lh-14) text-warn">{data.reason}</p>}
        {settings > 0 && <p className="text-[14px] leading-(--ds-lh-14) text-text-2">{translate(locale, 'xwhmServer.systemFiles.settingsDiffer', { count: settings })}</p>}
        {data.cut && <p className="text-[14px] leading-(--ds-lh-14) text-warn">{translate(locale, 'xwhmServer.systemFiles.cut')}</p>}
        {programs.length > 0 && (
          <DataTable
            rows={programs}
            getRowId={file => file.path}
            getRowLabel={file => file.path}
            pageSize={10}
            searchable={programs.length > 10}
            searchMatcher={(file, query) => file.path.toLowerCase().includes(query)}
            columns={[
              {
                id: 'path', header: translate(locale, 'xwhmServer.common.file'), mobileRole: 'primary',
                cell: file => (
                  <div className="space-y-1">
                    <Bdi className="font-mono text-[13px] wrap-anywhere">{file.path}</Bdi>
                    {fresh.has(file.path) && <div><StatusBadge tone="bad" label={translate(locale, 'xwhmServer.systemFiles.fresh')} /></div>}
                  </div>
                ),
              },
              { id: 'what', header: translate(locale, 'xwhmServer.systemFiles.what'), mobileRole: 'metric', cell: file => list.format(file.what.map(one => what[one] ?? one)) },
              { id: 'since', header: translate(locale, 'xwhmServer.systemFiles.since'), mobileRole: 'secondary', cell: file => <Bdi>{formatTimestamp(file.since, locale)}</Bdi> },
            ]}
          />
        )}
      </CardBody>
    </Card>
  )
}
