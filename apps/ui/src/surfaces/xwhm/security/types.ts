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
  /** The services of the server, their ports, and whether a program answers there. */
  readonly doors?: readonly { readonly id: string; readonly ports: readonly string[]; readonly fixed: boolean; readonly answers: boolean | null }[]
  /** The rules that open a port no service of the server has. */
  readonly opened?: readonly { readonly rule: string; readonly answers: boolean | null }[]
  /** What the server keeps open for its own programs; `sources` counts the addresses, null for everybody. */
  readonly passages?: readonly {
    readonly port: number
    readonly udp: boolean
    readonly reason: 'database' | 'shared_folders' | 'program'
    readonly sources: number | null
    readonly answers: boolean | null
  }[]
  /** Whether this web server can ask a visitor to prove a browser. */
  readonly visitorCheck?: boolean
  /** Whether the list of the networks of every country is on the server. */
  readonly countryDatabase?: boolean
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
