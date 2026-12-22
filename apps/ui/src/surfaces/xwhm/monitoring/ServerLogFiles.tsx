import { Download } from 'lucide-react'
import { useState } from 'react'
import {
  Bdi,
  Button,
  Card,
  CardBody,
  CardFooter,
  CardHeader,
  ConfirmDialog,
  DataTable,
  ErrorState,
  Select,
  Skeleton,
  StatusBadge,
  useToast,
} from '../../../components/index.ts'
import { apiGet, apiPost } from '../../../lib/api-client.ts'
import { formatBytes, formatDateTime, formatNumber } from '../../../lib/formatters.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { extractErrorInfo } from '../server/shared.tsx'
import './messages.ts'

interface RawLogs {
  readonly server: string
  readonly directory: string
  readonly state: 'read' | 'unavailable'
  readonly files: readonly {
    readonly name: string
    readonly sizeBytes: number
    readonly mtime: string | null
    readonly compressed: boolean
    readonly downloadable: boolean
  }[]
}

/** The log files the web servers write, as they are on the disk. */
export function RawLogFiles() {
  const { locale, t } = useI18n()
  const [server, setServer] = useState('nginx')
  const path = `/api/server/logs/raw/${server}`
  const { data, error, reload } = useLiveResource(
    (signal) => apiGet<RawLogs>(path, { signal }),
    { deps: [path, locale], topics: ['state'] },
  )
  if (error) return <ErrorState message={extractErrorInfo(error, locale).message} onRetry={() => void reload()} />
  if (!data) return <Skeleton heightClass="h-60" />
  return (
    <DataTable
      rows={data.files}
      getRowId={(row) => row.name}
      getRowLabel={(row) => row.name}
      searchable
      toolbarExtra={
        <Select
          ariaLabel={translate(locale, 'xwhmMonitoring.serverLogFiles.webServer')}
          value={server}
          onValueChange={setServer}
          options={[{ value: 'nginx', label: 'nginx' }, { value: 'apache', label: 'Apache' }]}
        />
      }
      emptyTitle={data.state === 'read'
        ? translate(locale, 'xwhmMonitoring.serverLogFiles.noLogFiles')
        : translate(locale, 'xwhmMonitoring.serverLogFiles.webServerHasNoLog')}
      columns={[
        { id: 'name', header: translate(locale, 'xwhmMonitoring.serverLogFiles.file'), mobileRole: 'primary', sortValue: (row) => row.name, cell: (row) => <Bdi className="font-mono text-text">{row.name}</Bdi> },
        { id: 'size', header: translate(locale, 'xwhmMonitoring.common.size'), numeric: true, mobileRole: 'metric', sortValue: (row) => row.sizeBytes, cell: (row) => formatBytes(row.sizeBytes, locale) },
        { id: 'mtime', header: translate(locale, 'xwhmMonitoring.serverLogFiles.lastWritten'), mobileRole: 'secondary', sortValue: (row) => row.mtime ?? '', cell: (row) => <Bdi>{row.mtime ? formatDateTime(row.mtime, locale) : '—'}</Bdi> },
        {
          id: 'actions', header: t('common.actions'), align: 'end', mobileRole: 'actions',
          cell: (row) => row.downloadable
            ? (
                <a className="ds-btn ds-btn-secondary ds-btn-sm" href={`${path}/${encodeURIComponent(row.name)}`} download={row.name}>
                  <Download className="size-4 me-1.5" />
                  {translate(locale, 'xwhmMonitoring.serverLogFiles.download')}
                </a>
              )
            : <span className="text-[12px] text-muted">{row.sizeBytes === 0 ? translate(locale, 'xwhmMonitoring.serverLogFiles.empty') : translate(locale, 'xwhmMonitoring.serverLogFiles.tooLargeDownload')}</span>,
        },
      ]}
    />
  )
}

interface LogSettings {
  readonly archive: boolean
  /** `null` keeps a log until it is removed by hand. */
  readonly retentionDays: number | null
}

interface RetentionView {
  readonly serverDefaults: LogSettings
  readonly rotation:
    | { readonly state: 'unavailable' }
    | {
      readonly state: 'read'
      readonly lastRun: string | null
      readonly failures: readonly unknown[]
      readonly pending: readonly unknown[]
      readonly hold: { readonly days: number; readonly maxBytes: number }
    }
  readonly accounts: readonly {
    readonly accountId: string
    readonly username: string
    readonly domain: string
    readonly settings: LogSettings
    readonly source: 'account' | 'server'
  }[]
}

/** How long each account's site logs are kept, and how the last rotation went. */
export function LogRetention() {
  const { locale, t } = useI18n()
  const { data, error, reload } = useLiveResource(
    (signal) => apiGet<RetentionView>('/api/server/logs/retention', { signal }),
    { deps: [locale], topics: ['state'] },
  )
  if (error) return <ErrorState message={extractErrorInfo(error, locale).message} onRetry={() => void reload()} />
  if (!data) return <Skeleton heightClass="h-60" />
  const { rotation } = data
  return (
    <DataTable
      rows={data.accounts}
      getRowId={(row) => row.accountId}
      getRowLabel={(row) => row.username}
      searchable
      toolbarExtra={rotation.state === 'read'
        ? (
            <div className="flex flex-wrap items-center gap-2 text-[13px] text-text-2">
              <span>{translate(locale, 'xwhmMonitoring.serverLogFiles.lastRotation')} <Bdi>{rotation.lastRun ? formatDateTime(rotation.lastRun, locale) : '—'}</Bdi></span>
              {rotation.failures.length > 0 && <StatusBadge tone="bad" label={`${translate(locale, 'common.failed')}: ${formatNumber(rotation.failures.length, locale)}`} />}
            </div>
          )
        : <StatusBadge tone="warn" label={translate(locale, 'xwhmMonitoring.serverLogFiles.rotationStateCouldNotRead')} />}
      emptyTitle={translate(locale, 'xwhmMonitoring.serverLogFiles.noAccounts')}
      columns={[
        {
          id: 'account', header: translate(locale, 'xwhmMonitoring.common.account'), mobileRole: 'primary', sortValue: (row) => row.username,
          cell: (row) => (
            <div>
              <Bdi className="font-medium text-text">{row.username}</Bdi>
              <div className="text-[12px] text-text-2"><Bdi>{row.domain}</Bdi></div>
            </div>
          ),
        },
        {
          id: 'days', header: translate(locale, 'xwhmMonitoring.serverLogFiles.kept'), mobileRole: 'metric', sortValue: (row) => row.settings.retentionDays ?? 0,
          cell: (row) => row.settings.retentionDays === null
            ? translate(locale, 'xwhmMonitoring.serverLogFiles.untilRemoved')
            : translate(locale, 'xwhmMonitoring.serverLogFiles.retentiondaysDays', { retentionDays: row.settings.retentionDays }),
        },
        {
          id: 'archives', header: translate(locale, 'xwhmMonitoring.serverLogFiles.monthlyArchives'),
          cell: (row) => row.settings.archive ? t('common.enabled') : t('common.disabled'),
        },
        {
          id: 'source', header: translate(locale, 'xwhmMonitoring.serverLogFiles.set'), mobileRole: 'secondary',
          cell: (row) => row.source === 'account' ? translate(locale, 'xwhmMonitoring.serverLogFiles.account') : translate(locale, 'xwhmMonitoring.serverLogFiles.serverDefault'),
        },
      ]}
    />
  )
}

interface CleanupCategory {
  readonly id: string
  readonly files: number | null
  readonly bytes: number | null
  readonly largest: readonly { readonly path: string; readonly bytes: number }[]
}

const CATEGORIES: Readonly<Record<string, string>> = {
  web: 'xwhmMonitoring.serverLogFiles.categories.web',
  mail: 'xwhmMonitoring.serverLogFiles.categories.mail',
  system: 'xwhmMonitoring.serverLogFiles.categories.system',
  site: 'xwhmMonitoring.serverLogFiles.categories.site',
  journal: 'xwhmMonitoring.serverLogFiles.categories.journal',
}

/** Frees the space that server logs take, by category. */
export function LogCleanup() {
  const { locale } = useI18n()
  const { pushToast } = useToast()
  const { data, error, reload } = useLiveResource(
    (signal) => apiGet<{ categories: readonly CleanupCategory[] }>('/api/server/host-tools/log-cleanup', { signal }),
    { deps: [locale], topics: ['state'] },
  )
  const [chosen, setChosen] = useState<readonly string[]>([])
  const [confirming, setConfirming] = useState(false)
  if (error) return <ErrorState message={extractErrorInfo(error, locale).message} onRetry={() => void reload()} />
  if (!data) return <Skeleton heightClass="h-60" />
  const label = (id: string) => {
    const key = CATEGORIES[id]
    return key ? translate(locale, key) : id
  }
  const clean = async () => {
    const answer = await apiPost<{ freedBytes: number; failed: number }>('/api/server/host-tools/log-cleanup', { categories: chosen })
    setChosen([])
    pushToast({
      tone: answer.failed > 0 ? 'warn' : 'ok',
      title: translate(locale, 'xwhmMonitoring.serverLogFiles.freedFreedbytes', { freedBytes: formatBytes(answer.freedBytes, locale) }),
      description: answer.failed > 0
        ? translate(locale, 'xwhmMonitoring.serverLogFiles.notCleanedFailed', { failed: formatNumber(answer.failed, locale) })
        : undefined,
    })
    await reload()
  }
  return (
    <Card>
      <CardHeader
        title={translate(locale, 'xwhmMonitoring.serverLogFiles.freeSpaceOldServerLogs')}
        subtitle={translate(locale, 'xwhmMonitoring.serverLogFiles.rotatedFilesRemovedSiteError')}
      />
      <CardBody>
        <fieldset className="grid gap-4 sm:grid-cols-2 lg:grid-cols-3">
          <legend className="sr-only">{translate(locale, 'xwhmMonitoring.serverLogFiles.logCategories')}</legend>
          {data.categories.map(row => (
            <label key={row.id} className="flex items-start gap-2 min-h-[44px] cursor-pointer">
              <input
                type="checkbox"
                className="mt-1 size-4 accent-accent shrink-0"
                checked={chosen.includes(row.id)}
                disabled={row.bytes === 0}
                onChange={(event) => {
                  const on = event.currentTarget.checked
                  setChosen(list => on ? [...list, row.id] : list.filter(id => id !== row.id))
                }}
              />
              <span className="grid gap-1 min-w-0">
                <span className="text-text">{label(row.id)}</span>
                <span className="text-[13px] text-text-2 tabular-nums">
                  {row.bytes === null ? translate(locale, 'xwhmMonitoring.serverLogFiles.sizeNotKnown') : formatBytes(row.bytes, locale)}
                  {row.files !== null && ` · ${translate(locale, 'xwhmMonitoring.serverLogFiles.filesFiles', { files: row.files })}`}
                </span>
              </span>
            </label>
          ))}
        </fieldset>
      </CardBody>
      <CardFooter>
        <Button variant="danger" disabled={chosen.length === 0} onClick={() => setConfirming(true)}>
          {translate(locale, 'xwhmMonitoring.serverLogFiles.cleanChosenLogs')}
        </Button>
      </CardFooter>
      <ConfirmDialog
        reversible={false}
        open={confirming}
        onOpenChange={setConfirming}
        title={translate(locale, 'xwhmMonitoring.serverLogFiles.cleanLogs')}
        description={translate(locale, 'xwhmMonitoring.serverLogFiles.whatTheyHoldLostCannot')}
        targetLabel={chosen.map(label).join(translate(locale, 'common.listSeparator'))}
        confirmLabel={translate(locale, 'xwhmMonitoring.serverLogFiles.clean')}
        destructive
        onConfirm={clean}
      />
    </Card>
  )
}
