import { Check, X, type LucideIcon } from 'lucide-react'
import { formatNumber } from '../lib/formatters.ts'
import { loadNamespace, useI18n } from '../lib/i18n.tsx'

await loadNamespace('setup')

export type NodeState = 'done' | 'current' | 'running' | 'waiting' | 'failed' | 'warned' | 'skipped'

export interface StepNode {
  readonly id: string
  readonly icon: LucideIcon
  readonly label: string
  /** A short line under the name: what the step holds, or how long it took. */
  readonly note?: string
  readonly state: NodeState
  readonly onOpen?: () => void
}

const TONES: Record<NodeState, string> = {
  done: 'bg-ok-soft border-ok text-ok',
  current: 'bg-accent-fill border-accent-fill text-on-accent',
  running: 'bg-accent-fill border-accent-fill text-on-accent',
  waiting: 'bg-surface border-line text-muted',
  failed: 'bg-bad-soft border-bad text-bad',
  warned: 'bg-warn-soft border-warn text-warn',
  skipped: 'bg-sunken border-line text-muted',
}

const BADGES: Partial<Record<NodeState, readonly [LucideIcon, string]>> = {
  done: [Check, 'bg-ok text-surface'],
  failed: [X, 'bg-bad text-surface'],
}

/** The way through the install: each stop keeps its own icon and takes the colour of its state. */
export function StepBar({ nodes, label }: { readonly nodes: readonly StepNode[]; readonly label: string }) {
  const { t, locale } = useI18n()
  // The stop being worked on or stopped at; the last one once every stop is behind.
  const open = nodes.findIndex(node => !['done', 'skipped', 'waiting'].includes(node.state))
  const at = open < 0 ? nodes.length - 1 : open
  const here = nodes[at]
  return (
    <nav aria-label={label} className="@container/steps min-w-0">
      <ol className="flex list-none items-start p-0">
        {nodes.map((node, index) => {
          const Icon = node.icon
          const badge = BADGES[node.state]
          const BadgeIcon = badge?.[0]
          const active = node.state === 'current' || node.state === 'running'
          const circle = (
            <span data-state={node.state} className={`setup-node relative inline-flex size-10 shrink-0 items-center justify-center rounded-pill border-2 @min-[40rem]/steps:size-12 ${TONES[node.state]}`}>
              <Icon className="size-5" aria-hidden="true" />
              {badge && BadgeIcon && (
                <span className={`absolute -bottom-1 -end-1 inline-flex size-5 items-center justify-center rounded-pill border-2 border-surface ${badge[1]}`}>
                  <BadgeIcon className="size-3" strokeWidth={3} aria-hidden="true" />
                </span>
              )}
            </span>
          )
          const words = (
            <span className="hidden max-w-36 text-center @min-[40rem]/steps:block">
              <span className={`block text-[13px] leading-(--ds-lh-13) font-semibold ${active ? 'text-accent' : node.state === 'waiting' || node.state === 'skipped' ? 'text-muted' : 'text-text'}`}>{node.label}</span>
              {node.note && <span className="block text-[12px] leading-(--ds-lh-12) text-muted tabular-nums">{node.note}</span>}
            </span>
          )
          const state = <span className="sr-only">{t(`setup.nodeStates.${node.state}`)}</span>
          return (
            <li key={node.id} className={`relative flex min-w-0 items-start ${index === 0 ? '' : 'grow'}`} aria-current={active ? 'step' : undefined}>
              {index > 0 && <span aria-hidden="true" data-filled={nodes[index - 1]?.state === 'done'} className="setup-link mx-1 mt-[19px] min-w-3 grow @min-[40rem]/steps:mx-2 @min-[40rem]/steps:mt-[23px]" />}
              {node.onOpen ? (
                <button type="button" onClick={node.onOpen} className="flex min-h-11 min-w-11 cursor-pointer flex-col items-center gap-2 rounded-control">
                  {circle}{words}<span className="sr-only @min-[40rem]/steps:hidden">{node.label}</span>{state}
                </button>
              ) : (
                <span className="flex flex-col items-center gap-2">{circle}{words}<span className="sr-only @min-[40rem]/steps:hidden">{node.label}</span>{state}</span>
              )}
            </li>
          )
        })}
      </ol>
      {here && (
        <p className="mt-3 text-[14px] leading-(--ds-lh-14) @min-[40rem]/steps:hidden" aria-hidden="true">
          <span className="text-muted tabular-nums">{t('setup.stepOf', { current: formatNumber(at + 1, locale), total: formatNumber(nodes.length, locale) })}</span>{' '}
          <span className="font-semibold text-text">{here.label}</span>
        </p>
      )}
    </nav>
  )
}
