import type { PendingChange } from '../firewall-confirmation.ts'
import type { StagedRules } from '../FirewallDraft.tsx'
import type { PrefixList } from '../prefix-lists.ts'
import type { FirewallObservation } from '../types.ts'

export type DoorMode = 'open' | 'chosen' | 'closed'
export interface DoorAccess { readonly mode: DoorMode; readonly sources: readonly string[] }

export interface FirewallRule {
  readonly id: string
  readonly kind: 'port' | 'ip' | 'forward' | 'icmp' | 'prefix-list'
  readonly action: 'allow' | 'deny' | 'reject'
  readonly protocol: 'tcp' | 'udp' | 'both' | null
  readonly port: string | null
  readonly source: string | null
  readonly forwardTo: string | null
  readonly list: string | null
  readonly comment: string
  readonly enabled: boolean
}

export interface Countries {
  readonly mode: 'block' | 'allow'
  readonly scope: 'sign-in' | 'sites'
  readonly codes: readonly string[]
}

export interface Firewall {
  readonly rules: readonly FirewallRule[]
  readonly prefixLists: readonly PrefixList[]
  readonly revision: string
  readonly enabled: boolean
  readonly blockPing: boolean
  readonly doors: Readonly<Record<string, DoorAccess>>
  readonly countries: Countries | null
  readonly trusted: readonly string[]
  /** Whether the rules hold on the ports of the websites, the panels and SSH too. */
  readonly everyPort: boolean
  readonly observation: FirewallObservation | null
  readonly session: { readonly ip: string | null }
  readonly pending: PendingChange | null
  readonly confirmWindowSeconds: number
  readonly staged: StagedRules | null
}

/** The answer to a change: what is saved. The page reads the host's own state again after it. */
export type FirewallChange = Omit<Firewall, 'observation'>

export interface Ban {
  readonly address: string
  readonly expiresSec?: number
  readonly timeoutSec?: number
  readonly reason?: 'sign_in' | 'flood' | 'hand'
}

export interface Bans {
  readonly state: 'read' | 'unavailable' | 'not_installed'
  readonly bans?: readonly Ban[]
}

/** Runs one change, reads the page again and says what went wrong; true when it went through. */
export type Change = (send: () => Promise<unknown>, done?: string) => Promise<boolean>

export const isShipped = (rule: FirewallRule) => rule.id.startsWith('default-')

/** One entry of the card that says who can come in. */
export interface Entrance {
  readonly id: string
  readonly kind: 'door' | 'rule' | 'passage'
  readonly ports: readonly string[]
  /** `look` asks for a decision: the port is open to everybody and no program answers. */
  readonly state: 'look' | 'open' | 'chosen' | 'closed'
  /** How many addresses may enter; null for everybody. */
  readonly sources: number | null
  /** Whether a program answers; null when that is not known. */
  readonly answers: boolean | null
  readonly fixed: boolean
  readonly udp: boolean
  readonly rule?: FirewallRule
  readonly reason?: 'database' | 'shared_folders' | 'program'
}

const WEIGHT = { look: 0, open: 1, chosen: 2, closed: 3 } as const

/** What stands open and for whom: the services of the server, the rules that open a port, and what the server opened itself. */
export function entrances({ doors, rules, observation }: Pick<Firewall, 'doors' | 'rules' | 'observation'>): readonly Entrance[] {
  const services = (observation?.doors ?? []).map((seen): Entrance => {
    const access = doors[seen.id]
    const state = seen.fixed ? 'open' : access?.mode ?? 'open'
    return {
      id: seen.id, kind: 'door', ports: seen.ports, state, answers: seen.answers, fixed: seen.fixed, udp: false,
      sources: state === 'chosen' ? access?.sources.length ?? 0 : null,
    }
  })
  const byRule = (observation?.opened ?? []).flatMap((seen): readonly Entrance[] => {
    const rule = rules.find(one => one.id === seen.rule)
    if (!rule) return []
    const everybody = rule.source === null && rule.list === null
    return [{
      id: rule.id, kind: 'rule', ports: [rule.port ?? '*'], answers: seen.answers, fixed: false, udp: rule.protocol === 'udp', rule,
      state: everybody ? seen.answers === false ? 'look' : 'open' : 'chosen', sources: everybody ? null : 1,
    }]
  })
  const own = (observation?.passages ?? []).map((seen): Entrance => ({
    id: `passage-${seen.port}-${seen.udp}-${seen.reason}`, kind: 'passage', ports: [String(seen.port)], answers: seen.answers, fixed: true,
    udp: seen.udp, reason: seen.reason, sources: seen.sources, state: seen.sources === null ? 'open' : 'chosen',
  }))
  return [...services, ...byRule, ...own].toSorted((a, b) => WEIGHT[a.state] - WEIGHT[b.state])
}

/** One address or network on each line, without the empty lines. */
export const linesOf = (text: string): readonly string[] => [...new Set(text.split(/[\s,]+/).filter(Boolean))]
