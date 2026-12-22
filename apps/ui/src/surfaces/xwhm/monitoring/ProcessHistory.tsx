import { Skull } from 'lucide-react'
import { useState } from 'react'
import { Bdi, Button, ConfirmDialog, DataTable, ErrorState, Select, Skeleton, StatusBadge, useToast } from '../../../components/index.ts'
import { apiGet, apiPost } from '../../../lib/api-client.ts'
import { formatDateTime, formatNumber, formatPercent } from '../../../lib/formatters.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { PolicyCard, type PolicyView } from '../server/PolicyCard.tsx'
import { extractErrorInfo } from '../server/shared.tsx'
import './messages.ts'

interface ProcessReport {
  readonly samples: number
  readonly sampleMinutes: number
  readonly users: readonly { readonly user: string; readonly domain: string | null; readonly cpuPercent: number; readonly memoryPercent: number; readonly dbProcesses: number }[]
  readonly top: readonly { readonly user: string; readonly domain: string | null; readonly comm: string; readonly peakCpuPercent: number }[]
}

/** What each user and program used over a day, from the samples the server keeps. */
export function ProcessHistory() {
  const { locale } = useI18n()
  const [day, setDay] = useState('today')
  const { data, error, reload } = useLiveResource(
    (signal) => apiGet<{ day: string; report: ProcessReport | null }>(`/api/server/services/process-log?day=${day}`, { signal }),
    { deps: [day, locale], topics: ['host:metrics'] },
  )
  if (error) return <ErrorState message={extractErrorInfo(error, locale).message} onRetry={() => void reload()} />
  if (!data) return <Skeleton heightClass="h-60" />
  const noSamples = translate(locale, 'xwhmMonitoring.processHistory.noSamplesDay')
  return (
    <div className="space-y-6">
      <DataTable
        rows={data.report?.users ?? []}
        getRowId={(row) => row.user}
        getRowLabel={(row) => row.user}
        searchable
        toolbarExtra={
          <div className="flex flex-wrap items-center gap-2 text-[13px] text-text-2">
            <Select
              ariaLabel={translate(locale, 'xwhmMonitoring.processHistory.day')}
              value={day}
              onValueChange={setDay}
              options={[{ value: 'today', label: translate(locale, 'xwhmMonitoring.processHistory.todayUtc') }, { value: 'yesterday', label: translate(locale, 'xwhmMonitoring.processHistory.yesterdayUtc') }]}
            />
            {data.report && (
              <span>{translate(locale, 'xwhmMonitoring.processHistory.averageSamplesSamplesOneEvery', { samples: formatNumber(data.report.samples, locale), sampleMinutes: data.report.sampleMinutes })}</span>
            )}
          </div>
        }
        emptyTitle={noSamples}
        columns={[
          {
            id: 'user', header: translate(locale, 'xwhmMonitoring.processHistory.user'), mobileRole: 'primary', sortValue: (row) => row.user,
            cell: (row) => (
              <div>
                <Bdi className="font-mono font-medium text-text">{row.user}</Bdi>
                {row.domain && <div className="text-[12px] text-text-2"><Bdi>{row.domain}</Bdi></div>}
              </div>
            ),
          },
          { id: 'cpu', header: translate(locale, 'xwhmMonitoring.common.cpu'), numeric: true, mobileRole: 'metric', sortValue: (row) => row.cpuPercent, cell: (row) => formatPercent(row.cpuPercent, locale) },
          { id: 'memory', header: translate(locale, 'xwhmMonitoring.common.memory'), numeric: true, mobileRole: 'secondary', sortValue: (row) => row.memoryPercent, cell: (row) => formatPercent(row.memoryPercent, locale) },
          { id: 'db', header: translate(locale, 'xwhmMonitoring.processHistory.databaseProcesses'), numeric: true, sortValue: (row) => row.dbProcesses, cell: (row) => formatNumber(row.dbProcesses, locale) },
        ]}
      />
      <DataTable
        rows={(data.report?.top ?? []).map((row, index) => ({ ...row, id: String(index) }))}
        getRowId={(row) => row.id}
        getRowLabel={(row) => row.comm}
        emptyTitle={noSamples}
        columns={[
          { id: 'comm', header: translate(locale, 'xwhmMonitoring.processHistory.heaviestPrograms'), mobileRole: 'primary', cell: (row) => <Bdi className="font-mono text-text">{row.comm}</Bdi> },
          { id: 'user', header: translate(locale, 'xwhmMonitoring.processHistory.user'), mobileRole: 'secondary', cell: (row) => <Bdi className="font-mono">{row.user}</Bdi> },
          { id: 'peak', header: translate(locale, 'xwhmMonitoring.processHistory.highestCpu'), numeric: true, mobileRole: 'metric', sortValue: (row) => row.peakCpuPercent, cell: (row) => formatPercent(row.peakCpuPercent, locale) },
        ]}
      />
    </div>
  )
}

interface KillerView extends PolicyView {
  readonly checklist: readonly string[]
  readonly runs: readonly {
    readonly at: string
    readonly trigger: string
    readonly state: string
    readonly killed: readonly unknown[]
    readonly trustedSkipped: number
  }[]
}

const KILLER = '/api/server/sec/process-killer'

/** Stops chat bots and proxies that accounts leave running in the background. */
export function ProcessKiller() {
  const { locale } = useI18n()
  const { pushToast } = useToast()
  const [pending, setPending] = useState<{ readonly reload: () => Promise<void>; readonly names: readonly string[] } | null>(null)

  const run = async () => {
    const result = await apiPost<{ state: string; killed: readonly unknown[] }>(`${KILLER}/run`, {})
    const read = result.state === 'completed'
    pushToast({
      tone: read ? 'ok' : 'bad',
      title: read
        ? translate(locale, 'xwhmMonitoring.processHistory.stoppedKilledcountProcesses', { killedCount: result.killed.length })
        : translate(locale, 'xwhmMonitoring.processHistory.processListCouldNotRead'),
    })
    await pending?.reload()
  }

  return (
    <>
      <PolicyCard<KillerView>
        endpoint={KILLER}
        title={translate(locale, 'xwhmMonitoring.processHistory.backgroundProcessKiller')}
        subtitle={translate(locale, 'xwhmMonitoring.processHistory.everyNightServerStopsPrograms')}
        actions={(view, reload) => (
          <Button size="sm" variant="danger" leadingIcon={<Skull className="size-4" />} onClick={() => setPending({ reload, names: Array.isArray(view.policy.names) ? view.policy.names.map(String) : [] })}>
            {translate(locale, 'xwhmMonitoring.common.runNow')}
          </Button>
        )}
        observed={(view) => {
          const last = view.runs[0]
          return (
            <div className="flex flex-wrap items-center gap-2 text-[14px] text-text-2">
              <span>{translate(locale, 'xwhmMonitoring.common.lastRun')}</span>
              {last
                ? (
                    <>
                      <Bdi>{formatDateTime(last.at, locale)}</Bdi>
                      <StatusBadge
                        tone={last.state === 'completed' ? 'ok' : 'bad'}
                        label={last.state === 'completed'
                          ? translate(locale, 'xwhmMonitoring.processHistory.stoppedKilledcount', { killedCount: last.killed.length })
                          : translate(locale, 'xwhmMonitoring.processHistory.processListNotReadable')}
                      />
                    </>
                  )
                : <span>{translate(locale, 'xwhmMonitoring.processHistory.notRunYet')}</span>}
            </div>
          )
        }}
        fields={(view) => [
          { id: 'enabled', kind: 'switch', initial: false, label: translate(locale, 'xwhmMonitoring.processHistory.runEveryNight') },
          { id: 'names', kind: 'lines', initial: '', label: translate(locale, 'xwhmMonitoring.processHistory.programsStopOnePerLine'), hint: `${translate(locale, 'xwhmMonitoring.processHistory.knownPrograms')} ${view.checklist.join(', ')}` },
          { id: 'trustedUsers', kind: 'lines', initial: '', label: translate(locale, 'xwhmMonitoring.processHistory.accountsLeftAloneOnePer') },
        ]}
      />
      <ConfirmDialog
        targetLabel={pending?.names.join(', ') ?? ''}
        reversible={false}
        open={pending !== null}
        onOpenChange={(open) => { if (!open) setPending(null) }}
        title={translate(locale, 'xwhmMonitoring.processHistory.stopListedProgramsNow')}
        description={translate(locale, 'xwhmMonitoring.processHistory.matchingProcessesHostingAccountsEnd')}
        confirmLabel={translate(locale, 'xwhmMonitoring.processHistory.stopThem')}
        destructive
        onConfirm={run}
      />
    </>
  )
}
