import { useContext } from 'react'
import { useI18n } from '../lib/i18n.tsx'
import { HeaderReadFails } from '../lib/page-reads.ts'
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

export function LiveReadState({ state: given, detail, className = '' }: LiveReadStateProps) {
  const { t } = useI18n()
  const readFails = useContext(HeaderReadFails)
  const state = given === 'verified' && readFails ? 'unavailable' : given
  const labelKey =
    state === 'verified'
      ? 'states.verified'
      : state === 'host-gated'
        ? 'states.hostGated'
        : 'states.unavailable'

  return (
    <span role="status" className={`inline-flex min-w-0 max-w-full flex-wrap items-center gap-x-2 gap-y-1 ${className}`.trim()} data-capability-state={state}>
      <StatusBadge tone={TONE_MAP[state]} label={t(labelKey)} />
      {detail && <span className="min-w-0 wrap-anywhere text-pretty text-[13px] leading-(--ds-lh-13) text-text-2">{detail}</span>}
    </span>
  )
}
