import { useI18n } from '../lib/i18n.tsx'
import { StatusBadge, type StatusTone } from './StatusBadge.tsx'

/** A saved switch beside what the host runs: only the host says that something runs. */
export type RunningState = 'running' | 'not-running' | 'off' | 'unknown'

/** `observed` is what the host reported; `null` or missing when it reported nothing. */
export function runningState(saved: boolean, observed: boolean | null | undefined): RunningState {
  if (observed === null || observed === undefined) return 'unknown'
  if (observed) return 'running'
  return saved ? 'not-running' : 'off'
}

export const runningTone: Record<RunningState, StatusTone> = {
  running: 'ok',
  'not-running': 'bad',
  off: 'warn',
  unknown: 'neutral',
}

export interface RunningBadgeProps {
  readonly state: RunningState
  readonly running: string
  readonly off: string
}

export function RunningBadge({ state, running, off }: RunningBadgeProps) {
  const { t } = useI18n()
  const label = state === 'running'
    ? running
    : state === 'off'
      ? off
      : t(state === 'not-running' ? 'states.savedNotRunning' : 'states.notObserved')
  return <StatusBadge tone={runningTone[state]} label={label} />
}
