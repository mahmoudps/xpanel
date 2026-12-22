import type { RunningState } from '../../../components/RunningBadge.tsx'
import type { RoutePageDef, RouteSectionDef, Surface } from '../../../lib/types.ts'

export interface WorkspacePageProps {
  readonly surface: Surface
  readonly section: RouteSectionDef
  readonly page: RoutePageDef
}

export interface SecurityCheckItem {
  readonly id: string
  readonly title: string
  readonly category: 'ssh' | 'firewall' | 'waf' | 'flood' | 'access' | 'isolation' | 'antivirus' | 'config'
  readonly status: 'ok' | 'warn' | 'bad' | 'info'
  readonly summary: string
  readonly observed?: string | null
  /** The observed value is a setting's own text, not a word of the interface. */
  readonly technical?: boolean
  readonly route?: string
}

/** What the kernel filters now, whatever is saved. */
export interface FirewallObservation {
  readonly state: 'read' | 'unavailable'
  readonly filtering: boolean
  readonly trafficLimits: boolean
  readonly bans: boolean
  readonly observedAt: string
}

/** The observation when the host answered. */
export const readFirewall = (seen: FirewallObservation | null | undefined): FirewallObservation | null =>
  seen?.state === 'read' ? seen : null

/** Whether the kernel refuses the addresses the SSH autoban bans. */
export type AutobanEnforcement = 'enforced' | 'not_enforced' | 'disabled' | 'unavailable'

export const autobanState: Record<AutobanEnforcement, RunningState> = {
  enforced: 'running',
  not_enforced: 'not-running',
  disabled: 'off',
  unavailable: 'unknown',
}
