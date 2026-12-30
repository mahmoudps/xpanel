import { Globe, Server } from 'lucide-react'
import type { ReactNode } from 'react'
import { useSecurityText } from '../i18n.ts'
import '../messages.ts'

export interface Gate {
  readonly id: string
  readonly icon: ReactNode
  readonly name: string
  readonly note: string
  /** What it stopped; null when nobody counts it. */
  readonly count: number | null
  readonly off?: boolean
}

interface End { readonly name: string; readonly note: string; readonly count: number | null }

export interface GatePathProps {
  readonly label: string
  readonly start: End
  readonly gates: readonly Gate[]
  readonly end: End
  readonly chosen: string | null
  /** Null shows everything again. */
  readonly onChoose: (gate: string | null) => void
}

/** What a gate took out, against the gate that took most: a bar beside the way on a phone, and down from it on a wide page. */
const Fall = ({ percent }: { readonly percent: string }) => (
  <svg className="ds-gate__fall" aria-hidden="true">
    <rect className="ds-gate__along" width={percent} height="100%" rx="4" />
    <rect className="ds-gate__down" width="100%" height={percent} rx="4" />
  </svg>
)

/** The way of a connection or a request through the gates, and what each one stopped. A gate opens its own events. */
export function GatePath({ label, start, gates, end, chosen, onChoose }: GatePathProps) {
  const { formatNum } = useSecurityText()
  const most = Math.max(0, ...gates.map(gate => gate.count ?? 0))
  const shown = (count: number | null) => count === null ? '—' : formatNum(count)
  const point = (which: 'start' | 'end', { name, note, count }: End) => (
    <li>
      <div className="ds-gate" data-start={which === 'start' || undefined} data-end={which === 'end' || undefined}>
        <span className="ds-gate__node" aria-hidden="true">
          {which === 'start' ? <Globe className="size-5" /> : <Server className="size-5" />}
        </span>
        <span className="ds-gate__name">{name}</span>
        <span className="ds-gate__count">{shown(count)}</span>
        <span className="ds-gate__note">{note}</span>
      </div>
    </li>
  )
  return (
    <section className="ds-card" aria-label={label}>
      <ol className="ds-gates">
        {point('start', start)}
        {gates.map(gate => {
          const inside = (
            <>
              <span className="ds-gate__node" aria-hidden="true">{gate.icon}</span>
              <span className="ds-gate__name">{gate.name}</span>
              <span className="ds-gate__count">{shown(gate.count)}</span>
              <span className="ds-gate__note">{gate.note}</span>
            </>
          )
          return (
            <li key={gate.id}>
              {gate.off || gate.count === null ? <div className="ds-gate" data-off={gate.off || undefined}>{inside}</div> : (
                <button type="button" className="ds-gate" aria-pressed={chosen === gate.id}
                  onClick={() => onChoose(chosen === gate.id ? null : gate.id)}>
                  {inside}
                  {most > 0 && <Fall percent={`${(gate.count / most * 100).toFixed(1)}%`} />}
                </button>
              )}
            </li>
          )
        })}
        {point('end', end)}
      </ol>
    </section>
  )
}
