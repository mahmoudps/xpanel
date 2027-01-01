import type { RowOffer } from '../../../components/DataTable.tsx'
import { ApiError, apiPost } from '../../../lib/api-client.ts'

/** A source server as the import records name it, with the host key root confirmed. */
export interface Endpoint {
  readonly host: string
  readonly port: number
  readonly hostKeyFingerprint: string
}

export type SourcePanel = 'cpanel' | 'linux' | 'xpanel' | 'directadmin' | 'plesk' | 'hestia' | 'cyberpanel' | 'aapanel' | 'virtualmin' | 'cloudpanel'

/** What an account of the source is here already; a new one has none. */
export interface Standing {
  readonly state: 'moved' | 'moving' | 'fetched' | 'failed' | 'taken' | 'removed'
  readonly reason: string | null
  readonly importId: string | null
}

export interface SourceAccount {
  readonly user: string
  /** Its name at the source, when that is not the one used here: a login, or a domain where accounts are named so. */
  readonly sourceAccount?: string | null
  readonly domain?: string | null
  /** Its other domains, without the main one. */
  readonly domains: readonly string[]
  readonly plan?: string
  readonly diskBytes: number | null
  readonly suspended?: boolean
  readonly databases?: readonly { readonly name: string; readonly bytes: number | null }[]
  readonly standing: Standing | null
}

export interface SourceFacts {
  readonly panel: SourcePanel
  /** A panel the import does not read, on a server listed as one without a panel. */
  readonly otherPanel?: string | null
  /** What the source holds and the list does not offer: names this server cannot take, sites without a folder. */
  readonly unlisted?: readonly string[]
  /** How many more there are than [unlisted] names. */
  readonly unlistedMore?: number
  readonly os: string | null
  readonly freeBytes: number | null
  readonly stagingFreeBytes: number | null
  /** Named when the home folders here stand on a disk of their own. */
  readonly homeFreeBytes?: number | null
  readonly memoryFreeBytes: number | null
  readonly importLimit: number
  readonly tools: readonly string[]
  readonly databasesRead: boolean
}

export interface SourceInventory {
  readonly source: SourceFacts
  readonly accounts: readonly SourceAccount[]
}

/** An account that was left out of a move, and why: it is here already, or it cannot come as it is. */
export interface Skipped {
  readonly user: string
  readonly state: Standing['state'] | 'refused'
  readonly reason: string | null
}

export interface MoveReview {
  readonly source: Pick<SourceFacts, 'importLimit'>
  readonly accounts: readonly { readonly user: string }[]
  readonly skipped: readonly Skipped[]
  readonly digest: string
  readonly parallelism: number
  readonly stagingRequiredBytes: number
  readonly blocking: readonly string[]
  readonly warnings: readonly string[]
}

/** An import record as far as a move shows it. */
export interface MoveRecord {
  readonly id: string
  readonly state: 'uploading' | 'queued' | 'fetching' | 'inspecting' | 'review' | 'importing' | 'imported' | 'syncing' | 'failed'
  /** Where the account comes from, with its name there. */
  readonly ssh?: (Endpoint & { readonly cpanelUser: string }) | null
  /** The move it is a part of. An account that was fetched on its own has none. */
  readonly queue?: string | null
  /** Its main domain. */
  readonly domain?: string | null
  /** Its name here, once that is known. */
  readonly targetUsername?: string | null
  /** The panel works on it now or will by itself. */
  readonly running: boolean
  readonly error: string | null
  /** Every job of the account in order, those of earlier tries too; while the record runs, the last one is at work. */
  readonly jobIds?: readonly string[]
  /** When its turn came and how long it took. An account that was fetched on its own has neither. */
  readonly startedAt?: string | null
  readonly seconds?: number | null
  readonly result?: { readonly notArrived?: number } | null
  /** The account a finished import made, while that one is here. */
  readonly createdAccountId?: string | null
  readonly createdAt: string
}

export type MoveState = Standing['state'] | 'new'

/** The states in the order a reader looks for them. */
export const MOVE_STATES: readonly MoveState[] = ['new', 'moving', 'moved', 'fetched', 'failed', 'taken', 'removed']

export interface MoveRow {
  readonly user: string
  /** Null until the source answered: its records alone show a move that runs. */
  readonly account: SourceAccount | null
  readonly state: MoveState
  readonly reason: string | null
  readonly record: MoveRecord | null
}

export const sourceName = ({ host, port }: Pick<Endpoint, 'host' | 'port'>) => port === 22 ? host : `${host}:${port}`

const sameSource = (a: Pick<Endpoint, 'host' | 'port'>, b: Pick<Endpoint, 'host' | 'port'>) =>
  a.host.trim().toLowerCase() === b.host.trim().toLowerCase() && a.port === b.port

const ended = (rec: MoveRecord) => rec.state === 'imported' || rec.state === 'syncing'
/** In the queue or at work; a finished account that is synced again stays a finished one. */
export const isMoving = (rec: MoveRecord) => !ended(rec) && (rec.running || !['review', 'failed'].includes(rec.state))

/** How far a record came with its account, as the server ranks them: the furthest one speaks for the account. */
function progressOf(rec: MoveRecord): number {
  if (ended(rec)) return rec.createdAccountId ? 3 : 0
  return isMoving(rec) ? 2 : 1
}

/** The records are live and the list is as old as its reading, so a record says more than the standing it came with. */
function stateOf(standing: Standing | null, rec: MoveRecord | null): Pick<MoveRow, 'state' | 'reason'> {
  const listed = standing && { state: standing.state, reason: standing.reason }
  if (rec && progressOf(rec) === 3) return { state: 'moved', reason: null }
  if (rec && isMoving(rec)) return { state: 'moving', reason: null }
  if (listed?.state === 'taken') return listed
  if (rec && ended(rec)) return listed?.state === 'removed' ? listed : { state: 'removed', reason: null }
  if (rec) return rec.state === 'failed' ? { state: 'failed', reason: rec.error } : { state: 'fetched', reason: null }
  // The record went meanwhile: stopped before its start, or deleted. An account that was made stays.
  return listed?.state === 'moved' || listed?.state === 'removed' ? listed : { state: 'new', reason: null }
}

/** One row per account of the source, or per record of it while the source was not read. */
export function moveRows(endpoint: Endpoint, accounts: readonly SourceAccount[] | null, records: readonly MoveRecord[]): readonly MoveRow[] {
  const furthest = new Map<string, MoveRecord>()
  for (const rec of records) {
    if (!rec.ssh || !sameSource(rec.ssh, endpoint)) continue
    const user = rec.ssh.cpanelUser
    const held = furthest.get(user)
    const ahead = held ? progressOf(rec) - progressOf(held) : 1
    if (ahead > 0 || (ahead === 0 && rec.createdAt >= held!.createdAt)) furthest.set(user, rec)
  }
  const row = (user: string, account: SourceAccount | null): MoveRow => {
    const record = furthest.get(user) ?? null
    return { user, account, record, ...stateOf(account?.standing ?? null, record) }
  }
  return accounts ? accounts.map(account => row(account.user, account)) : [...furthest.keys()].sort().map(user => row(user, null))
}

export interface MoveCounts {
  readonly all: number
  readonly moved: number
  readonly moving: number
  readonly failed: number
  /** Those a move takes that did not start. */
  readonly left: number
  readonly taken: number
  readonly removed: number
}

export function countRows(rows: readonly MoveRow[]): MoveCounts {
  const of = (...states: readonly MoveState[]) => rows.filter(row => states.includes(row.state)).length
  return { all: rows.length, moved: of('moved'), moving: of('moving'), failed: of('failed'), left: of('new', 'fetched'), taken: of('taken'), removed: of('removed') }
}

/** The accounts of the moves that run now, with those that are through; an earlier move is no part of them. */
export function runningRows(rows: readonly MoveRow[]): readonly MoveRow[] {
  const queues = new Set(rows.filter(row => row.state === 'moving').map(row => row.record?.queue))
  return rows.filter(row => row.state === 'moving' || (row.record?.queue && queues.has(row.record.queue)))
}

/** Whether a name answers the search. `www.` goes without saying: a source never lists it beside its domain. */
export const nameMatches = (name: string | null | undefined, query: string): boolean =>
  Boolean(name?.toLowerCase().includes(query.trim().toLowerCase().replace(/^www\./, '')))

/** Every domain and both names of an account answer the search. */
export function matchesRow({ user, account, record }: MoveRow, query: string): boolean {
  return [user, account?.sourceAccount, account?.domain ?? record?.domain, ...(account?.domains ?? [])].some(name => nameMatches(name, query))
}

export function filterRows(rows: readonly MoveRow[], state: MoveState | '', plan: string | null): readonly MoveRow[] {
  return rows.filter(row => (!state || row.state === state) && (plan === null || (row.account?.plan ?? '') === plan))
}

/** The sources that were used before, the last one first, each with the key that was confirmed last. */
export function knownSources(records: readonly MoveRecord[]): readonly (Endpoint & { readonly usedAt: string; readonly moving: boolean })[] {
  const found: (Endpoint & { usedAt: string; moving: boolean })[] = []
  for (const rec of [...records].sort((a, b) => b.createdAt.localeCompare(a.createdAt))) {
    if (!rec.ssh) continue
    const moving = isMoving(rec)
    const known = found.find(source => sameSource(source, rec.ssh!))
    if (known) known.moving ||= moving
    else found.push({ host: rec.ssh.host, port: rec.ssh.port, hostKeyFingerprint: rec.ssh.hostKeyFingerprint, usedAt: rec.createdAt, moving })
  }
  return found
}

export const SOURCE_PLAN = 'from-source'
/** The most accounts one request takes. */
export const MOVE_LIMIT = 500

export interface MoveOptions {
  /** Import each account as soon as it was fetched; otherwise it waits for a review. */
  readonly importNow: boolean
  /** A plan here, or `SOURCE_PLAN`. */
  readonly plan: string
  readonly mailRouting: boolean
  readonly cleanup: boolean
  /** The name of a single chosen account here, when it gets another one. */
  readonly target: string
}

export const DEFAULT_OPTIONS: MoveOptions = { importNow: true, plan: SOURCE_PLAN, mailRouting: true, cleanup: true, target: '' }

export type SiteChoice = { readonly domain: string; readonly databases: readonly string[] }
export type Sites = Readonly<Record<string, SiteChoice>>

export const siteFor = (sites: Sites, user: string): SiteChoice =>
  Object.hasOwn(sites, user) ? sites[user]! : { domain: '', databases: [] }

/** A folder of a server without a panel that no web server is seen to serve: its domain is asked. */
export const needsSite = (panel: SourcePanel, account: SourceAccount) => panel === 'linux' && !account.sourceAccount

/** How an account can be chosen. One that was deleted here comes back only when the reader asks for it by itself. */
export function offerOf({ account, state }: MoveRow): RowOffer {
  if (!account || state === 'moved' || state === 'moving' || state === 'taken') return 'never'
  return state === 'removed' ? 'alone' : 'all'
}

/** The chosen accounts a request takes. One whose name is in use here goes by itself, under another name. */
export function movable(rows: readonly MoveRow[], options: MoveOptions): readonly (MoveRow & { readonly account: SourceAccount })[] {
  const renamed = rows.length === 1 && Boolean(options.target.trim())
  return rows.filter((row): row is MoveRow & { account: SourceAccount } =>
    offerOf(row) !== 'never' || (row.state === 'taken' && renamed))
}

/** How each account is imported as soon as it was fetched, with one of the two plans. */
interface ImportWith {
  readonly planFromSource?: true
  readonly planId?: string
  readonly importMailRouting: boolean
  readonly cleanup: 'all' | 'none'
}

export function moveRequest(endpoint: Endpoint, panel: SourcePanel, accounts: readonly SourceAccount[], options: MoveOptions, sites: Sites) {
  const asked = accounts.filter(account => needsSite(panel, account))
  const target = options.target.trim()
  const importWith: ImportWith = {
    ...(options.plan === SOURCE_PLAN ? { planFromSource: true } : { planId: options.plan }),
    importMailRouting: options.mailRouting,
    cleanup: options.cleanup ? 'all' : 'none',
  }
  return {
    host: endpoint.host,
    port: endpoint.port,
    hostKeyFingerprint: endpoint.hostKeyFingerprint,
    ...(accounts.length === 1
      ? { cpanelUser: accounts[0]!.user, ...(target ? { targetUsername: target } : {}) }
      : { cpanelUsers: accounts.map(account => account.user) }),
    ...(asked.length > 0 && {
      sites: Object.fromEntries(asked.map(({ user }) => {
        const site = siteFor(sites, user)
        return [user, { domain: site.domain.trim(), databases: site.databases }]
      })),
    }),
    ...(options.importNow && { importWith }),
  }
}

export type MoveRequest = ReturnType<typeof moveRequest>

/** Whether a review speaks of every chosen account; a partial one never starts a move. */
export function completeReview(review: MoveReview, chosen: number): boolean {
  return Boolean(review.digest) && Array.isArray(review.blocking) && Array.isArray(review.warnings)
    && Array.isArray(review.accounts) && Array.isArray(review.skipped)
    && chosen > 0 && review.accounts.length + review.skipped.length === chosen
    && Number.isFinite(review.source?.importLimit) && review.source.importLimit > 0
    && Number.isFinite(review.stagingRequiredBytes) && review.stagingRequiredBytes > 0
}

/** An answer that does not say what the request did: what runs now has to be looked up. */
const unconfirmed = () => new ApiError(0, 'Unconfirmed move', { verificationRequired: true })

/**
 * Reviews the chosen accounts and starts them at once when nothing blocks. `started` is how many went into the queue:
 * none when a check blocks the move or every account was left out. No `review` means that it did not speak of all of them.
 */
export async function startMove(request: MoveRequest, chosen: number): Promise<{ readonly review: MoveReview | null; readonly started: number }> {
  const review = await apiPost<MoveReview>('/api/transfers/cpanel-imports/ssh', request)
  if (!completeReview(review, chosen)) return { review: null, started: 0 }
  if (review.blocking.length > 0 || review.accounts.length === 0) return { review, started: 0 }
  const reply = await apiPost<{ cpanelImports: readonly { readonly id: string }[] }>(
    '/api/transfers/cpanel-imports/ssh', { ...request, reviewDigest: review.digest },
  )
  if (reply?.cpanelImports?.length !== review.accounts.length || !reply.cpanelImports.every(rec => rec.id)) throw unconfirmed()
  return { review, started: reply.cpanelImports.length }
}

/** Takes the accounts that did not start out of the queue, and answers how many; those at work end. */
export async function stopMove({ host, port }: Endpoint): Promise<number> {
  const { stopped } = await apiPost<{ stopped: number }>('/api/transfers/cpanel-imports/ssh/stop', { host, port })
  if (!Number.isInteger(stopped)) throw unconfirmed()
  return stopped
}
