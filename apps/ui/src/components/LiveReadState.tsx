import { useI18n } from '../lib/i18n.tsx'
import type { CapabilityState } from '../lib/types.ts'
import { StatusBadge, type StatusTone } from './StatusBadge.tsx'

export interface LiveReadStateProps {
  readonly state: CapabilityState
  readonly detail?: string
  readonly className?: string
}

const TONE_MAP: Record<CapabilityState, StatusTone> = {
  verified: 'ok',
  'host-gated': 'warn',
  unavailable: 'neutral',
}

export function LiveReadState({ state, detail, className = '' }: LiveReadStateProps) {
  const { t } = useI18n()
  const labelKey =
    state === 'verified'
      ? 'states.verified'
      : state === 'host-gated'
        ? 'states.hostGated'
        : 'states.unavailable'

  return (
    <span className={`inline-flex items-center gap-2 ${className}`.trim()} data-capability-state={state}>
      <StatusBadge tone={TONE_MAP[state]} label={t(labelKey)} />
      {detail && <span className="text-[13px] leading-[20px] text-muted">{detail}</span>}
    </span>
  )
}
