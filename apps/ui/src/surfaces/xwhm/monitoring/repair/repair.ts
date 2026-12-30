export type AreaId = 'databases' | 'packages' | 'folders' | 'dns' | 'space' | 'panel' | 'sites' | 'mail'
/** From customers feeling it now to nothing found, and an area nobody looked at yet. */
export type AreaState = 'now' | 'soon' | 'offer' | 'good' | 'unread'
type Facts = Readonly<Record<string, unknown>>

/** One thing an area can do, or only show. */
export interface Step {
  readonly id: string
  readonly kind: string
  readonly what: string
  readonly need: 'now' | 'soon' | 'offer'
  readonly count?: number
  readonly bytes?: number
  readonly names?: readonly string[]
  readonly chosen: boolean
  readonly can: boolean
  readonly undo: boolean
  readonly facts?: Facts
}

export interface AreaView {
  readonly id: AreaId
  readonly state: AreaState
  readonly checkedAt: string | null
  readonly failed: string | null
  readonly steps: readonly Step[]
  readonly facts: Facts | null
}

/** One repair that ended. */
export interface Done {
  readonly id: string
  readonly at: string
  readonly actor: string
  readonly area: AreaId
  readonly kind: string
  readonly what: string
  readonly count?: number
  readonly bytes?: number
  readonly failed?: string
  readonly facts?: Facts
  readonly kept?: string
  readonly undo: boolean
  readonly undoneAt?: string
}

export interface Night {
  readonly check: boolean
  readonly updates: boolean
  readonly folders: boolean
  readonly space: boolean
}

export interface RepairView {
  readonly areas: readonly AreaView[]
  readonly done: readonly Done[]
  readonly work: { readonly kind: 'check' | 'repair'; readonly at: string | null; readonly done: number; readonly total: number } | null
  readonly night: Night
  readonly nightRevision: string
  readonly nextNight: string
  readonly keepDays: number
}

export const numberOf = (facts: Facts | null | undefined, key: string): number | null => {
  const value = facts?.[key]
  return typeof value === 'number' ? value : null
}
export const textOf = (facts: Facts | null | undefined, key: string): string | null => {
  const value = facts?.[key]
  return typeof value === 'string' && value !== '' ? value : null
}

const PRESSING: readonly AreaState[] = ['now', 'soon', 'offer', 'unread', 'good']

/** The area that needs a person most. */
export const mostPressing = (areas: readonly AreaView[]): AreaView | undefined =>
  [...areas].sort((a, b) => PRESSING.indexOf(a.state) - PRESSING.indexOf(b.state))[0]

export const needRepair = (areas: readonly AreaView[]): number =>
  areas.filter(area => area.state === 'now' || area.state === 'soon').length

/** The kind that speaks for its area: the first of the most pressing steps, with all that belong to it. */
export function leading(area: AreaView): { readonly step: Step; readonly same: readonly Step[] } | null {
  const step = area.steps.find(one => one.need === area.state) ?? area.steps[0]
  if (!step) return null
  const family = (one: Step) => one.kind.split('-')[0]
  return { step, same: area.steps.filter(one => family(one) === family(step)) }
}

export const sumOf = (steps: readonly Pick<Step, 'count' | 'bytes'>[], key: 'count' | 'bytes'): number =>
  steps.reduce((sum, step) => sum + (step[key] ?? 0), 0)

/** One line of the plan. The trash of every account is one line: nobody picks among them. */
export interface Row extends Omit<Step, 'id'> {
  readonly key: string
  readonly ids: readonly string[]
}

export function rowsOf(steps: readonly Step[]): readonly Row[] {
  const trash = steps.filter(step => step.kind === 'trash')
  const rows = steps.filter(step => step.kind !== 'trash').map(({ id, ...step }): Row => ({ ...step, key: id, ids: [id] }))
  const first = trash[0]
  if (!first) return rows
  const { id: _, ...step } = first
  const row: Row = {
    ...step, key: 'trash', ids: trash.map(one => one.id), count: trash.length, bytes: sumOf(trash, 'bytes'), names: trash.map(one => one.what),
  }
  const at = rows.findIndex(one => one.kind === 'archive')
  return at < 0 ? [...rows, row] : [...rows.slice(0, at), row, ...rows.slice(at)]
}

/** What leaves for good, so that it is asked about first: old logs, customers' trash, packages a repair removes. */
export const goesForGood = (row: Row): boolean =>
  row.kind === 'logs' || row.kind === 'trash' || (row.kind.startsWith('packages-') && (row.names?.length ?? 0) > 0)

/** Repairs of one kind that ended together, as one entry. */
export interface Past extends Done {
  readonly together: number
}

const TOGETHER_MS = 10 * 60_000

export function pastOf(done: readonly Done[]): readonly Past[] {
  const all: Past[] = []
  for (const one of done) {
    const last = all.at(-1)
    const alone = (entry: Done) => entry.undo || entry.failed !== undefined || entry.undoneAt !== undefined || entry.kept !== undefined
    if (last && !alone(last) && !alone(one) && last.kind === one.kind && last.actor === one.actor
      && Date.parse(last.at) - Date.parse(one.at) < TOGETHER_MS) {
      all[all.length - 1] = {
        ...last, together: last.together + 1, count: (last.count ?? 0) + (one.count ?? 0), bytes: (last.bytes ?? 0) + (one.bytes ?? 0),
      }
    } else {
      all.push({ ...one, together: 1 })
    }
  }
  return all
}
