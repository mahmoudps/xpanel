import { Play, RotateCw, Square } from 'lucide-react'
import { Bdi, DateCell, StatusBadge } from '../../../components/index.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { PolicyCard } from './PolicyCard.tsx'
import { RecordList, type RecordsView } from './RecordList.tsx'
import { formatCount, formatTimestamp } from './shared.tsx'
import './messages.ts'

/** What systemd says about a unit of the host tools. */
export interface UnitObservation {
  readonly unit: string
  readonly loadState: string | null
  readonly activeState: string | null
  readonly restarts: number | null
  readonly startedAt: string | null
}

export function UnitStatus({ unit }: { readonly unit: UnitObservation }) {
  const { locale } = useI18n()
  const label = {
    active: translate(locale, 'xwhmServer.daemonList.running'),
    activating: translate(locale, 'xwhmServer.daemonList.starting'),
    inactive: translate(locale, 'xwhmServer.daemonList.stopped'),
    failed: translate(locale, 'common.failed'),
  }[unit.activeState ?? '']
  const tone = unit.activeState === 'active' ? 'ok' : unit.activeState === 'failed' ? 'bad' : 'neutral'
  return <StatusBadge tone={tone} label={label ?? unit.activeState ?? translate(locale, 'common.unknown')} />
}

interface Daemon {
  readonly id: string
  readonly name: string
  readonly command: string
  readonly user: string
  readonly directory: string
  readonly restart: string
  readonly enabled: boolean
  readonly remark: string
  readonly observed: UnitObservation
}

interface DaemonsView extends RecordsView<Daemon> {
  readonly users: readonly string[]
}

export function DaemonList() {
  const { locale } = useI18n()
  return (
    <div className="space-y-6">
      <RecordList<Daemon, DaemonsView>
        endpoint="/api/server/host-tools/daemons"
        nameOf={(row) => row.name}
        fields={(view) => [
          { id: 'name', kind: 'technical', initial: '', required: true, label: translate(locale, 'xwhmServer.common.name'), hint: translate(locale, 'xwhmServer.common.lowercaseLettersDigitsHyphens') },
          { id: 'command', kind: 'lines', initial: '', required: true, label: translate(locale, 'xwhmServer.daemonList.programArguments'), hint: translate(locale, 'xwhmServer.daemonList.fullPathProgramFirstLine') },
          { id: 'user', kind: 'select', initial: 'root', label: translate(locale, 'xwhmServer.daemonList.runs'), options: view.users.map(user => ({ value: user, label: user, technical: true })) },
          { id: 'directory', kind: 'technical', initial: '', label: translate(locale, 'xwhmServer.daemonList.workingFolder') },
          {
            id: 'restart', kind: 'select', initial: 'on-failure', label: translate(locale, 'xwhmServer.daemonList.startAgain'),
            options: [
              { value: 'on-failure', label: translate(locale, 'xwhmServer.daemonList.afterFailure') },
              { value: 'always', label: translate(locale, 'xwhmServer.daemonList.everyTimeEnds') },
            ],
          },
          { id: 'enabled', kind: 'switch', initial: true, label: translate(locale, 'xwhmServer.daemonList.startServer') },
          { id: 'remark', kind: 'text', initial: '', label: translate(locale, 'xwhmServer.common.remark') },
        ]}
        columns={() => [
          {
            id: 'name', header: translate(locale, 'xwhmServer.daemonList.daemon'), mobileRole: 'primary', sortValue: (row) => row.name,
            cell: (row) => (
              <div>
                <Bdi className="font-mono font-medium text-text">{row.name}</Bdi>
                {row.remark && <div className="text-[12px] text-text-2">{row.remark}</div>}
              </div>
            ),
          },
          { id: 'user', header: translate(locale, 'xwhmServer.daemonList.runs'), mobileRole: 'secondary', sortValue: (row) => row.user, cell: (row) => <Bdi className="font-mono">{row.user}</Bdi> },
          { id: 'state', header: translate(locale, 'common.status'), mobileRole: 'metric', cell: (row) => <UnitStatus unit={row.observed} /> },
          { id: 'started', header: translate(locale, 'xwhmServer.daemonList.started'), cell: (row) => <DateCell>{formatTimestamp(row.observed.startedAt, locale)}</DateCell> },
          { id: 'restarts', header: translate(locale, 'xwhmServer.daemonList.restarts'), numeric: true, cell: (row) => formatCount(row.observed.restarts, locale) },
        ]}
        actions={[
          { id: 'start', label: translate(locale, 'xwhmServer.daemonList.start'), icon: <Play className="size-4" />, done: translate(locale, 'xwhmServer.daemonList.startRequested'), disabled: (row) => row.observed.activeState === 'active' },
          { id: 'stop', label: translate(locale, 'xwhmServer.common.stop'), icon: <Square className="size-4" />, done: translate(locale, 'xwhmServer.daemonList.stoppedDone'), disabled: (row) => row.observed.activeState === 'inactive' },
          { id: 'restart', label: translate(locale, 'xwhmServer.common.restart'), icon: <RotateCw className="size-4" />, done: translate(locale, 'xwhmServer.daemonList.restartRequested') },
        ]}
        log="read"
        addLabel={translate(locale, 'xwhmServer.daemonList.addDaemon')}
        emptyTitle={translate(locale, 'xwhmServer.daemonList.noSupervisedDaemons')}
        emptyDescription={translate(locale, 'xwhmServer.daemonList.serverKeepsDaemonRunningStarts')}
        removeDescription={translate(locale, 'xwhmServer.daemonList.daemonStopsNoLongerStarts')}
      />
      <PolicyCard
        endpoint="/api/server/host-tools/daemon-profile"
        title={translate(locale, 'xwhmServer.daemonList.restartLimitsEveryDaemon')}
        subtitle={translate(locale, 'xwhmServer.daemonList.daemonEndsTooOftenLeft')}
        fields={() => [
          { id: 'restartSec', kind: 'number', initial: 3, min: 1, max: 600, label: translate(locale, 'xwhmServer.daemonList.waitBeforeRestartS') },
          { id: 'burst', kind: 'number', initial: 5, min: 1, max: 100, label: translate(locale, 'xwhmServer.daemonList.restartsAllowed') },
          { id: 'windowSec', kind: 'number', initial: 60, min: 10, max: 86400, label: translate(locale, 'xwhmServer.daemonList.countedWithinS') },
        ]}
      />
    </div>
  )
}
