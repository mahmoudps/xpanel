import { Bdi, DataTable, DateCell, StatusBadge, type StatusTone } from '../../../components/index.ts'
import { formatDateTime } from '../../../lib/formatters.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { PolicyCard, type PolicyView } from '../server/PolicyCard.tsx'
import './messages.ts'

interface UpdateRun {
  readonly at: string
  readonly outcome: 'installed' | 'nothing' | 'failed' | 'missed'
  readonly packages: readonly { readonly name: string; readonly from: string | null; readonly to: string }[]
  readonly restartRequired: boolean | null
  readonly reason: string | null
  readonly kernelLeftOut: boolean
}

interface SecurityUpdatesView extends PolicyView {
  readonly nextRunAt: string | null
  readonly running: boolean
  readonly waitingFor: string | null
  /** The program of the distribution that installs updates by itself too. */
  readonly systemTool: string | null
  readonly runs: readonly UpdateRun[]
}

function Runs({ view }: { readonly view: SecurityUpdatesView }) {
  const { locale } = useI18n()
  const outcomes: Record<UpdateRun['outcome'], { readonly tone: StatusTone; readonly label: string }> = {
    installed: { tone: 'ok', label: translate(locale, 'xwhmSoftware.securityUpdates.installed') },
    nothing: { tone: 'neutral', label: translate(locale, 'xwhmSoftware.securityUpdates.nothing') },
    failed: { tone: 'bad', label: translate(locale, 'xwhmSoftware.securityUpdates.failed') },
    missed: { tone: 'warn', label: translate(locale, 'xwhmSoftware.securityUpdates.missed') },
  }
  return (
    <DataTable
      rows={view.runs}
      getRowId={run => run.at}
      getRowLabel={run => formatDateTime(run.at, locale)}
      pageSize={10}
      emptyTitle={translate(locale, 'xwhmSoftware.securityUpdates.noRuns')}
      emptyDescription={translate(locale, 'xwhmSoftware.securityUpdates.noRunsHint')}
      columns={[
        { id: 'at', header: translate(locale, 'xwhmSoftware.securityUpdates.run'), mobileRole: 'primary', cell: run => <DateCell>{formatDateTime(run.at, locale)}</DateCell> },
        { id: 'outcome', header: translate(locale, 'xwhmSoftware.securityUpdates.result'), mobileRole: 'metric', cell: run => <StatusBadge {...outcomes[run.outcome]} /> },
        {
          id: 'packages', header: translate(locale, 'xwhmSoftware.securityUpdates.packages'), mobileRole: 'detail',
          cell: run => (
            <div className="space-y-2 text-[13px] leading-(--ds-lh-13)">
              {run.reason && <p className="text-text-2 wrap-anywhere">{run.reason}</p>}
              {run.kernelLeftOut && <p className="text-warn">{translate(locale, 'xwhmSoftware.securityUpdates.kernelLeftOut')}</p>}
              {run.packages.length > 0 && (
                <details>
                  <summary className="cursor-pointer">{translate(locale, 'xwhmSoftware.securityUpdates.packageCount', { count: run.packages.length })}</summary>
                  <ul className="mt-2 space-y-1">
                    {run.packages.map(one => (
                      <li key={one.name}><Bdi className="font-mono wrap-anywhere">{one.name} {one.from ? `${one.from} > ` : ''}{one.to}</Bdi></li>
                    ))}
                  </ul>
                </details>
              )}
              {!run.reason && !run.kernelLeftOut && run.packages.length === 0 && '—'}
            </div>
          ),
        },
        {
          id: 'restart', header: translate(locale, 'xwhmSoftware.securityUpdates.restart'), mobileRole: 'detail',
          cell: run => run.restartRequired === null ? '—'
            : run.restartRequired ? <StatusBadge tone="warn" label={translate(locale, 'xwhmSoftware.securityUpdates.restartNeeded')} />
            : translate(locale, 'xwhmSoftware.securityUpdates.restartNotNeeded'),
        },
      ]}
    />
  )
}

/** The daily installation of security updates alone, and what each run did. */
export function SecurityUpdates() {
  const { locale } = useI18n()
  const status = (view: SecurityUpdatesView) => {
    if (view.running) return <StatusBadge tone="info" label={translate(locale, 'xwhmSoftware.securityUpdates.running')} />
    if (view.waitingFor) {
      return <p className="text-[13px] leading-(--ds-lh-13) text-warn wrap-anywhere">{translate(locale, 'xwhmSoftware.securityUpdates.waiting')} {view.waitingFor}</p>
    }
    if (!view.nextRunAt) return <StatusBadge tone="neutral" label={translate(locale, 'xwhmSoftware.securityUpdates.off')} />
    return (
      <p className="text-[13px] leading-(--ds-lh-13) text-text-2">
        {translate(locale, 'xwhmSoftware.securityUpdates.nextRun')} <Bdi>{formatDateTime(view.nextRunAt, locale)}</Bdi>
      </p>
    )
  }
  return (
    <PolicyCard<SecurityUpdatesView>
      endpoint="/api/server/sec/security-updates"
      title={translate(locale, 'xwhmSoftware.securityUpdates.title')}
      subtitle={translate(locale, 'xwhmSoftware.securityUpdates.subtitle')}
      observed={status}
      fields={view => [
        {
          id: 'enabled', kind: 'switch', initial: false, label: translate(locale, 'xwhmSoftware.securityUpdates.enable'),
          hint: view.systemTool
            ? translate(locale, 'xwhmSoftware.securityUpdates.systemTool', { tool: view.systemTool })
            : translate(locale, 'xwhmSoftware.securityUpdates.enableHint'),
        },
        { id: 'hour', kind: 'number', initial: 4, min: 0, max: 23, required: true, label: translate(locale, 'xwhmSoftware.securityUpdates.hour'), hint: translate(locale, 'xwhmSoftware.securityUpdates.hourHint') },
      ]}
    >
      {view => <Runs view={view} />}
    </PolicyCard>
  )
}
