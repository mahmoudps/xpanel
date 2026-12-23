/** The contract of the setup service (rust/crates/xpanel-setup), which serves this page while a server is installed. */
export type CheckState = 'ok' | 'warn' | 'bad'
export type CheckId = 'system' | 'panel' | 'cgroups' | 'memory' | 'disk' | 'home' | 'ports' | 'address'

export interface Check {
  readonly id: CheckId
  readonly state: CheckState
  /** Names the sentence under the check: `setup.checks.<id>.<reason>`. */
  readonly reason: string
  readonly facts: Readonly<Record<string, string | number>>
}

export interface Choices {
  readonly hostname: string
  readonly certificate: boolean
  readonly addresses: readonly string[]
  readonly email: string
  readonly acceptTerms: boolean
  readonly php: string
  readonly mail: boolean
  readonly dns: boolean
  readonly dnsAddress: string
  readonly ftp: boolean
  readonly mariadb: boolean
  readonly modsecurity: boolean
}

export type ServiceId = 'mail' | 'dns' | 'ftp' | 'mariadb' | 'modsecurity'

export interface Survey {
  readonly release: string
  readonly system: string
  readonly processors: number
  readonly memoryBytes: number
  readonly diskFreeBytes: number
  /** Public addresses a browser reaches the server by, the one this page was opened on first. */
  readonly addresses: readonly string[]
  readonly checks: readonly Check[]
  /** What the server's own measurements suggest; every field of the form starts with it. */
  readonly suggested: Choices
  /** Where the suggested name came from. */
  readonly hostnameSource: 'server' | 'reverse-dns' | 'none'
  readonly phpVersions: readonly string[]
  /** Services this system cannot run. */
  readonly unavailable: readonly ServiceId[]
}

export type NameState = 'here' | 'elsewhere' | 'missing'

export interface NameCheck {
  readonly name: string
  readonly state: NameState
  readonly addresses: readonly string[]
}

export type RunKind = 'plan' | 'install' | 'certificate'
export type RunState = 'running' | 'succeeded' | 'failed'
export type StageId = 'prepare' | 'packages' | 'programs' | 'services' | 'certificate'
export type StageState = 'waiting' | 'running' | 'done' | 'failed' | 'skipped'

export interface Stage {
  readonly id: StageId
  readonly state: StageState
  readonly seconds: number | null
}

export interface Run {
  readonly id: number
  readonly kind: RunKind
  readonly state: RunState
  readonly startedAt: number
  readonly seconds: number
  /** Measured: finished stages and handled packages, never a guess from the clock. */
  readonly percent: number
  readonly stages: readonly Stage[]
  readonly packages: { readonly done: number; readonly total: number } | null
  /** The installer's own last error line of a failed run. */
  readonly error: string | null
  /** The panel is installed and runs, and only its certificate is missing. */
  readonly certificateMissing: boolean
}

export interface Overview {
  readonly survey: Survey
  readonly choices: Choices | null
  readonly run: Run | null
}

export interface PlanFacts {
  /** The command that installs the same choices without this page. */
  readonly command: string
}

export interface LogLine {
  readonly n: number
  readonly text: string
}

export class SetupError extends Error {
  readonly status: number
  readonly code: string
  constructor(status: number, code: string, message: string) {
    super(message)
    this.status = status
    this.code = code
  }
}

async function call<T>(method: 'GET' | 'POST', path: string, body?: unknown, signal?: AbortSignal): Promise<T> {
  const response = await fetch(path, {
    method,
    credentials: 'same-origin',
    headers: body === undefined ? undefined : { 'content-type': 'application/json' },
    body: body === undefined ? undefined : JSON.stringify(body),
    signal,
  })
  const answer = await response.json().catch(() => null) as (T & { code?: string; message?: string }) | null
  if (!response.ok || answer === null) {
    throw new SetupError(response.status, answer?.code ?? 'unreadable', answer?.message ?? '')
  }
  return answer
}

export const setupApi = {
  pair: (code: string) => call<{ ok: true }>('POST', '/api/pair', { code }),
  overview: () => call<Overview>('GET', '/api/overview'),
  names: (hostname: string, signal?: AbortSignal) => call<{ names: NameCheck[] }>('POST', '/api/names', { hostname }, signal),
  review: (choices: Choices) => call<PlanFacts>('POST', '/api/review', choices),
  start: (kind: RunKind, choices: Choices) => call<Run>('POST', '/api/runs', { kind, choices }),
  /** The administrator's first password, which the panel asks to replace at the first sign-in. */
  password: () => call<{ password: string }>('POST', '/api/password', {}),
}

/** Follows the run and its log; the browser reconnects by itself and goes on after the last line it holds. */
export function followRun(handlers: {
  readonly onRun: (run: Run) => void
  readonly onLines: (lines: readonly LogLine[]) => void
  readonly onLink: (up: boolean) => void
}): () => void {
  const source = new EventSource('/api/events')
  source.addEventListener('run', event => handlers.onRun(JSON.parse((event as MessageEvent<string>).data) as Run))
  source.addEventListener('lines', event => handlers.onLines(JSON.parse((event as MessageEvent<string>).data) as LogLine[]))
  source.addEventListener('open', () => handlers.onLink(true))
  source.addEventListener('error', () => handlers.onLink(false))
  return () => source.close()
}
