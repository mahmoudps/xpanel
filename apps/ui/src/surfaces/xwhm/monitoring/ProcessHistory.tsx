import { Skull } from 'lucide-react'
import { useState } from 'react'
import { Bdi, Button, ConfirmDialog, DataTable, ErrorState, Select, Skeleton, StatusBadge, useToast } from '../../../components/index.ts'
import { apiGet, apiPost } from '../../../lib/api-client.ts'
import { formatDateTime, formatNumber, formatPercent } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { PolicyCard, type PolicyView } from '../server/PolicyCard.tsx'
import { extractErrorInfo } from '../server/shared.tsx'
import { pick } from './i18n.ts'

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
  const noSamples = pick(locale, 'No samples for this day', 'لا توجد عينات لهذا اليوم')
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
              ariaLabel={pick(locale, 'Day', 'اليوم')}
              value={day}
              onValueChange={setDay}
              options={[{ value: 'today', label: pick(locale, 'Today (UTC)', 'اليوم (UTC)') }, { value: 'yesterday', label: pick(locale, 'Yesterday (UTC)', 'أمس (UTC)') }]}
            />
            {data.report && (
              <span>{pick(
                locale,
                `Average of ${formatNumber(data.report.samples, locale)} samples, one every ${data.report.sampleMinutes} min`,
                `متوسط ${formatNumber(data.report.samples, locale)} عينة، واحدة كل ${data.report.sampleMinutes} د`,
              )}</span>
            )}
          </div>
        }
        emptyTitle={noSamples}
        columns={[
          {
            id: 'user', header: pick(locale, 'User', 'المستخدم'), mobileRole: 'primary', sortValue: (row) => row.user,
            cell: (row) => (
              <div>
                <Bdi className="font-mono font-medium text-text">{row.user}</Bdi>
                {row.domain && <div className="text-[12px] text-text-2"><Bdi>{row.domain}</Bdi></div>}
              </div>
            ),
          },
          { id: 'cpu', header: pick(locale, 'CPU', 'المعالج'), numeric: true, mobileRole: 'metric', sortValue: (row) => row.cpuPercent, cell: (row) => formatPercent(row.cpuPercent, locale) },
          { id: 'memory', header: pick(locale, 'Memory', 'الذاكرة'), numeric: true, mobileRole: 'secondary', sortValue: (row) => row.memoryPercent, cell: (row) => formatPercent(row.memoryPercent, locale) },
          { id: 'db', header: pick(locale, 'Database processes', 'عمليات قاعدة البيانات'), numeric: true, sortValue: (row) => row.dbProcesses, cell: (row) => formatNumber(row.dbProcesses, locale) },
        ]}
      />
      <DataTable
        rows={(data.report?.top ?? []).map((row, index) => ({ ...row, id: String(index) }))}
        getRowId={(row) => row.id}
        getRowLabel={(row) => row.comm}
        emptyTitle={noSamples}
        columns={[
          { id: 'comm', header: pick(locale, 'Heaviest programs', 'أثقل البرامج'), mobileRole: 'primary', cell: (row) => <Bdi className="font-mono text-text">{row.comm}</Bdi> },
          { id: 'user', header: pick(locale, 'User', 'المستخدم'), mobileRole: 'secondary', cell: (row) => <Bdi className="font-mono">{row.user}</Bdi> },
          { id: 'peak', header: pick(locale, 'Highest CPU', 'أعلى معالج'), numeric: true, mobileRole: 'metric', sortValue: (row) => row.peakCpuPercent, cell: (row) => formatPercent(row.peakCpuPercent, locale) },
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
        ? pick(locale, `Stopped ${result.killed.length} processes`, `أُوقفت ${result.killed.length} عمليات`)
        : pick(locale, 'The process list could not be read, so nothing was stopped', 'تعذّرت قراءة قائمة العمليات، فلم يُوقف شيء'),
    })
    await pending?.reload()
  }

  return (
    <>
      <PolicyCard<KillerView>
        endpoint={KILLER}
        title={pick(locale, 'Background process killer', 'إيقاف العمليات الخلفية')}
        subtitle={pick(locale, 'Every night the server stops these programs when an account runs them.', 'يوقف الخادم هذه البرامج كل ليلة إذا شغّلها حساب.')}
        actions={(view, reload) => (
          <Button size="sm" variant="danger" leadingIcon={<Skull className="size-4" />} onClick={() => setPending({ reload, names: Array.isArray(view.policy.names) ? view.policy.names.map(String) : [] })}>
            {pick(locale, 'Run now', 'تشغيل الآن')}
          </Button>
        )}
        observed={(view) => {
          const last = view.runs[0]
          return (
            <div className="flex flex-wrap items-center gap-2 text-[14px] text-text-2">
              <span>{pick(locale, 'Last run', 'آخر تشغيل')}</span>
              {last
                ? (
                    <>
                      <Bdi>{formatDateTime(last.at, locale)}</Bdi>
                      <StatusBadge
                        tone={last.state === 'completed' ? 'ok' : 'bad'}
                        label={last.state === 'completed'
                          ? pick(locale, `Stopped ${last.killed.length}`, `أُوقف ${last.killed.length}`)
                          : pick(locale, 'Process list not readable', 'قائمة العمليات غير مقروءة')}
                      />
                    </>
                  )
                : <span>{pick(locale, 'not run yet', 'لم يعمل بعد')}</span>}
            </div>
          )
        }}
        fields={(view) => [
          { id: 'enabled', kind: 'switch', initial: false, label: pick(locale, 'Run every night', 'التشغيل كل ليلة') },
          { id: 'names', kind: 'lines', initial: '', label: pick(locale, 'Programs to stop, one per line', 'البرامج التي تُوقف، واحد في كل سطر'), hint: `${pick(locale, 'Known programs:', 'البرامج المعروفة:')} ${view.checklist.join(', ')}` },
          { id: 'trustedUsers', kind: 'lines', initial: '', label: pick(locale, 'Accounts left alone, one per line', 'الحسابات المستثناة، واحد في كل سطر') },
        ]}
      />
      <ConfirmDialog
        targetLabel={pending?.names.join(', ') ?? ''}
        reversible={false}
        open={pending !== null}
        onOpenChange={(open) => { if (!open) setPending(null) }}
        title={pick(locale, 'Stop the listed programs now?', 'إيقاف البرامج المذكورة الآن؟')}
        description={pick(locale, 'Matching processes of hosting accounts end at once and may lose unsaved work.', 'تنتهي العمليات المطابقة لحسابات الاستضافة فورًا وقد تفقد عملًا غير محفوظ.')}
        confirmLabel={pick(locale, 'Stop them', 'إيقافها')}
        destructive
        onConfirm={run}
      />
    </>
  )
}
