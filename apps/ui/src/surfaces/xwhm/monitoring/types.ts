import type { RoutePageDef, RouteSectionDef, Surface } from '../../../lib/types.ts'

export interface WorkspacePageProps {
  readonly surface: Surface
  readonly section: RouteSectionDef
  readonly page: RoutePageDef
}

export interface HostLimitObservation {
  readonly status: 'verified' | 'gaps' | 'unavailable'
  readonly checkedAccounts: number
  readonly unavailableAccounts: number
  readonly gaps: readonly ('memory' | 'pids' | 'io' | 'cpu' | 'disk')[]
}

export interface OverviewHostSample {
  readonly hostname?: string
  readonly load1?: number
  readonly load5?: number
  readonly load15?: number
  readonly cores?: number
  readonly cpuModel?: string
  readonly memory?: { readonly totalBytes: number; readonly availableBytes: number }
  readonly disk?: { readonly mount: string; readonly totalBytes: number; readonly usedBytes: number; readonly availableBytes: number }
  readonly inodes?: { readonly mount: string; readonly total: number; readonly used: number; readonly homeOnRoot?: boolean }
  readonly system?: string
  readonly kernel?: string
  readonly uptimeSeconds?: number
  readonly engine?: string
  readonly panelVersion?: string
  readonly panelDomain?: string
  readonly sampledAt?: string
  readonly nginxTest?: { readonly ok: boolean; readonly at: string }
  readonly apacheTest?: { readonly ok: boolean; readonly at: string }
  readonly enforcedLimits?: { readonly cpu: boolean; readonly memory: boolean; readonly io: boolean; readonly pids: boolean }
  readonly observedLimits?: HostLimitObservation
}

export interface OverviewHostService {
  readonly name: string
  readonly unit: string
  readonly version: string
  readonly active: boolean
  readonly enabled: boolean | null
  readonly rssMb: number | null
  readonly role: string
  readonly installed: boolean
  readonly checked: boolean
}

export interface OverviewCertificateRow {
  readonly names: readonly string[]
  readonly notAfter: string
}

export interface AutoSslSchedulerSummary {
  readonly state: 'active' | 'disabled' | 'unavailable'
  readonly nextRunAt: string | null
  readonly lastRunAt: string | null
  readonly reason: string | null
  readonly renewDays: number | null
}

export interface AuditEntry {
  readonly id: string | number
  readonly at: string
  readonly actor: string
  readonly action: string
  readonly target: string
  readonly detail: Record<string, unknown>
  readonly outcome: 'ok' | 'denied' | 'failed'
  readonly ip?: string | null
  readonly seq?: number
  readonly prevHash?: string
  readonly entryHash?: string
}

export interface AuditChainSummary {
  readonly status: 'verified' | 'unverified' | 'broken'
  readonly entriesVerified: number
  readonly totalEntries: number
  readonly lastSeq: number | null
  readonly brokenAtSeq: number | null
}

export interface PerformanceHistorySample {
  readonly at?: string
  readonly cpuPercent?: number | null
  readonly memoryMb?: number | null
  readonly load1?: number | null
}

export interface ServerOverviewPayload {
  readonly hostname: string | null
  readonly panelHostname: string | null
  readonly hostSample: OverviewHostSample | null
  readonly services: readonly OverviewHostService[] | null
  readonly driftCount: number | null
  readonly driftCheckedAt: string | null
  readonly autoSsl: AutoSslSchedulerSummary | null
  readonly certificates: readonly OverviewCertificateRow[]
  readonly nearLimits: readonly { readonly name: string; readonly note: string }[]
  readonly generationId: number | null
  readonly generationActivatedAt: string | null
  readonly rollbackGenerationId: number | null
  readonly performanceHistory: {
    readonly from?: string
    readonly to?: string
    readonly cpuPercent?: readonly (number | null)[]
    readonly memoryMb?: readonly (number | null)[]
    readonly samples?: readonly PerformanceHistorySample[]
  } | null
  readonly recentAudit: readonly AuditEntry[]
  readonly serverSettings: {
    readonly hostname?: string
    readonly nameservers?: readonly string[]
    readonly engine?: string
    readonly apacheMpm?: string
  } | null
}

export type HostJobStepState = 'pending' | 'running' | 'succeeded' | 'failed' | 'skipped' | 'unknown'

export interface HostJobStep {
  readonly id: string
  readonly title: string
  readonly titleValues?: Readonly<Record<string, string>>
  readonly state: HostJobStepState
  readonly exitCode: number | null
  readonly startedAt?: string | null
  readonly finishedAt?: string | null
  readonly durationMs?: number | null
}

export interface HostJobView {
  readonly id: string
  readonly referenceCode: string | null
  readonly kind: string
  readonly status: 'queued' | 'running' | 'succeeded' | 'failed' | 'cancelled'
  readonly progress: number
  /** In the reader's language; `summaryValues` are the technical values in it. */
  readonly summary: string
  readonly summaryValues: readonly string[]
  readonly accountId: string | null
  readonly actor: string
  readonly createdAt: string
  readonly startedAt: string | null
  readonly finishedAt: string | null
  readonly steps: readonly HostJobStep[]
  readonly error: string | null
  readonly failureClass: 'retryable' | 'permanent' | 'unknown_outcome' | null
  readonly cancelRequested: boolean
  readonly verification: { readonly ok: boolean; readonly detail: Record<string, unknown> } | null
  readonly logBytes: number
}

export interface HostJobLogPayload {
  readonly offset: number
  readonly nextOffset: number
  readonly totalBytes: number
  readonly text?: string
  readonly content?: string
  readonly truncated?: boolean
}

export type ServerHealthState = 'ok' | 'warning' | 'problem' | 'unavailable'
export type ServerHealthCheckId =
  | 'load'
  | 'memory'
  | 'swap'
  | 'disk-space'
  | 'disk-inodes'
  | 'services'
  | 'drift'
  | 'certificates'
  | 'reboot'
  | 'bandwidth'

export interface ServerHealthItem {
  readonly name: string
  readonly state: ServerHealthState
  readonly reason: string
  readonly evidence: string
}

export interface ServerHealthCheck {
  readonly id: ServerHealthCheckId
  readonly state: ServerHealthState
  readonly reason: string
  readonly evidence: string
  readonly items?: readonly ServerHealthItem[]
  readonly omitted?: number
}

export interface ServerHealthReport {
  readonly observedAt: string
  readonly host: 'read' | 'unavailable'
  readonly thresholds: {
    readonly loadPerCore: { readonly warning: number; readonly problem: number }
    readonly memoryAvailablePercent: { readonly warning: number; readonly problem: number }
    readonly swapUsedPercent: { readonly warning: number; readonly problem: number }
    readonly diskUsedPercent: { readonly warning: number; readonly problem: number }
    readonly inodeUsedPercent: { readonly warning: number; readonly problem: number }
    readonly certificateExpiryDays: number
    readonly bandwidthUsedPercent: { readonly warning: number; readonly problem: number }
  }
  readonly counts: Readonly<Record<ServerHealthState, number>>
  readonly checks: readonly ServerHealthCheck[]
}

export interface AlertBound {
  readonly unit: 'per-processor' | 'percent' | 'days'
  readonly direction: 'above' | 'below'
  readonly min: number
  readonly max: number
  readonly decimals: 0 | 1
  readonly default: number
}

export interface AlertRule {
  readonly id: ServerHealthCheckId
  readonly enabled: boolean
  readonly threshold: number | null
}

export interface QuietWindow {
  readonly start: string
  readonly end: string
}

export interface AlertResult {
  readonly id: ServerHealthCheckId
  readonly enabled: boolean
  readonly threshold: number | null
  readonly state: 'firing' | 'ok' | 'unavailable' | 'disabled'
  readonly severity: 'critical' | 'warning' | null
  readonly health: ServerHealthState
  readonly value: number | null
  readonly matches: readonly string[]
  readonly evidence: string
  readonly firstFiredAt: string | null
}

export interface AlertDeliveryLogEntry {
  readonly at: string
  readonly noticeId: string
  readonly kind: 'firing' | 'resolved' | 'test' | 'login'
  readonly ruleId: ServerHealthCheckId | null
  readonly channel: 'email' | 'webhook' | 'telegram' | null
  readonly result: 'sent' | 'failed' | 'gave_up' | 'no_channel'
  readonly attempt: number
  readonly error: string | null
  readonly status: number | null
}

export interface MonitoringAlertsView {
  readonly state: 'default' | 'saved' | 'invalid'
  readonly rules: readonly AlertRule[]
  readonly quiet: QuietWindow | null
  readonly updatedAt: string | null
  readonly updatedBy: string | null
  readonly revision: string
  readonly bounds: Readonly<Record<ServerHealthCheckId, AlertBound | null>>
  readonly delivery: {
    readonly scheduler: {
      readonly everyMinutes: number
      readonly lastRun: { readonly at: string; readonly result: 'evaluated' | 'host_unavailable' | 'rules_invalid' } | null
    }
    readonly state: 'none' | 'read' | 'invalid'
    readonly channels: {
      readonly alerts: boolean
      readonly email: number
      readonly webhook: boolean
      readonly active: readonly ('email' | 'webhook' | 'telegram')[]
    }
    readonly pending: readonly {
      readonly noticeId: string
      readonly kind: string
      readonly ruleId: ServerHealthCheckId | null
      readonly channel: 'email' | 'webhook' | 'telegram'
      readonly attempts: number
      readonly nextAt: string
    }[]
    readonly log: readonly AlertDeliveryLogEntry[]
  }
  readonly evaluationState: 'none' | 'read' | 'invalid'
  readonly evaluation: {
    readonly evaluatedAt: string
    readonly observedAt: string
    readonly host: 'read' | 'unavailable'
    readonly rulesRevision: string
    readonly quiet: boolean
    readonly results: readonly AlertResult[]
  } | null
}

export interface SupportSummaryPayload {
  readonly summary: {
    readonly observedAt: string
    readonly host: 'read' | 'unavailable'
    readonly versions: {
      readonly panel: { readonly state: 'read' | 'unavailable'; readonly version: string | null; readonly releasePath: string | null }
      readonly node: string
    }
    readonly os: {
      readonly profile: { readonly id: string; readonly versionId: string; readonly family: string }
      readonly release: { readonly state: 'read' | 'unavailable'; readonly id: string | null; readonly versionId: string | null; readonly prettyName: string | null }
    }
    readonly uptime: { readonly state: 'read' | 'unavailable'; readonly seconds: number | null }
    readonly services: {
      readonly state: 'read' | 'unavailable'
      readonly items: readonly { readonly id: string; readonly label: string; readonly unit: string | null; readonly state: string }[]
    }
    readonly generation: {
      readonly state: 'read' | 'none' | 'unavailable'
      readonly id: number | null
      readonly status: string | null
      readonly createdAt: string | null
      readonly testedAt: string | null
      readonly activatedAt: string | null
      readonly checksum: string | null
    }
    readonly drift: {
      readonly state: 'read' | 'none' | 'unavailable'
      readonly generationId: number | null
      readonly manifestMissing: boolean | null
      readonly count: number | null
      readonly byReason: Readonly<Record<string, number>>
    }
    readonly failedJobs: {
      readonly state: 'read' | 'unavailable'
      readonly items: readonly {
        readonly id: string
        readonly referenceCode: string | null
        readonly kind: string
        readonly failureClass: string | null
        readonly createdAt: string
        readonly startedAt: string | null
        readonly finishedAt: string | null
        readonly error: string | null
        readonly steps: readonly { readonly id: string; readonly state: string; readonly exitCode: number | null }[]
      }[]
    }
  } | null
  readonly manifest: {
    readonly id: string
    readonly schemaVersion: number
    readonly format: string
    readonly sections: readonly { readonly id: string; readonly text: string }[]
    readonly excluded: readonly { readonly id: string; readonly text: string }[]
  }
  readonly contact:
    | { readonly state: 'configured'; readonly url: string | null; readonly email: string | null }
    | { readonly state: 'not-configured' }
    | { readonly state: 'unavailable' }
}

export interface RepairDiagnostic {
  readonly id: string
  readonly area: 'packages' | 'services' | 'configuration'
  readonly state: 'ok' | 'problem' | 'unavailable'
  readonly cause: string
  readonly evidence: string
  readonly repair: {
    readonly id: string
    readonly available: boolean
    readonly reason?: string
    readonly kind: 'job' | 'existing-workflow'
    readonly href?: string
  }
}

export interface RepairReport {
  readonly observedAt: string
  readonly family: 'debian' | 'rhel'
  readonly revision: string
  readonly diagnostics: readonly RepairDiagnostic[]
}

export interface RepairPreview {
  readonly repairId: string
  readonly source: string
  readonly state: 'ready' | 'unavailable'
  readonly reason?: string
  readonly install: readonly string[]
  readonly remove: readonly string[]
  readonly configure: readonly string[]
  readonly counts: { readonly install: number; readonly remove: number; readonly configure: number }
  readonly removalFingerprint: string
  readonly evidence: string
}

export interface ConfigurationHealthView {
  readonly state: 'read' | 'unavailable'
  readonly observedAt: string
  readonly revision: string | null
  readonly generation: { readonly id: number; readonly checksum: string } | null
  readonly desired: { readonly revision: number; readonly checksum: string } | null
  readonly drift: 'clean' | 'drift' | 'unavailable'
  readonly manifest: 'linked' | 'missing' | 'unavailable'
  readonly pending: boolean | null
  readonly managedFiles: number | null
  readonly targets: readonly {
    readonly token: string
    readonly path: string
    readonly reason: 'missing' | 'content_mismatch' | 'metadata_mismatch'
    readonly expectedChecksum: string
    readonly observedChecksum: string | null
  }[]
  readonly tests: readonly {
    readonly name: string
    readonly state: 'passed' | 'failed' | 'unavailable'
    readonly exitCode: number | null
  }[]
  readonly canRepair: boolean
  readonly repairReason: string
}

export type PerformanceWindow = '1h' | '24h' | '7d'
export type PerformanceMetric = 'cpuPercent' | 'memoryMb' | 'load1' | 'processes' | 'diskMb'

export interface PerformancePoint {
  readonly at: string
  readonly samples: number
  readonly values: Readonly<Record<PerformanceMetric, { readonly avg: number; readonly max: number; readonly observedAt: string } | null>>
}

export interface PerformanceHistory {
  readonly state: 'read' | 'unavailable'
  readonly window: PerformanceWindow
  readonly from: string
  readonly to: string
  readonly observedAt: string | null
  readonly bucketSeconds: number
  readonly samples: number
  readonly truncated: boolean
  readonly points: readonly PerformancePoint[]
  readonly reason?: string
}

export interface TrafficReport {
  readonly scope: 'server'
  readonly observedAt: string
  readonly interfaces: {
    readonly state: 'read' | 'partial' | 'unavailable'
    readonly intervalMs: number
    readonly skipped: number
    readonly items: readonly {
      readonly name: string
      readonly state: 'read' | 'counter_reset'
      readonly receivedBps: number | null
      readonly sentBps: number | null
    }[]
  }
  readonly http: {
    readonly state: 'read' | 'partial' | 'unavailable'
    readonly rows: readonly {
      readonly domain: string
      readonly account: string
      readonly requests: number
      readonly receivedBytes: number
      readonly sentBytes: number
      readonly errors: number
    }[]
    readonly accounts: readonly {
      readonly account: string
      readonly requests: number
      readonly receivedBytes: number
      readonly sentBytes: number
      readonly errors: number
    }[]
    readonly readSites: number
    readonly omittedRows: number
    readonly omittedSites: number
    readonly unavailableSites: number
    readonly skippedLines: number
    readonly truncated: boolean
    readonly from: string | null
    readonly to: string | null
  }
  readonly history: { readonly state: 'unavailable'; readonly reason: string }
}

export interface MonitoringRingSample {
  readonly observedAt: string
  readonly rxBps?: number | null
  readonly txBps?: number | null
  readonly readBps?: number | null
  readonly writeBps?: number | null
  readonly iops?: number | null
  readonly summary: string
}

export interface MonitoringHistoryRingResponse {
  readonly kind: 'traffic' | 'io'
  readonly capacity: number
  readonly count: number
  readonly observedAt: string
  readonly samples: readonly MonitoringRingSample[]
}

export interface IoWorkspaceView {
  readonly state: 'read' | 'partial' | 'unavailable'
  readonly reason: string | null
  readonly observedAt: string | null
  readonly host: {
    readonly cpuPercent: number | null
    readonly memoryUsedBytes: number | null
    readonly memoryTotalBytes: number | null
    readonly loadAvg1m: number | null
    readonly psiSomeAvg10: number | null
    readonly psiFullAvg10: number | null
    readonly awaitMs: number | null
  } | null
  readonly disk: {
    readonly state: 'read' | 'idle' | 'unavailable'
    readonly observedAt: string | null
    readonly intervalSeconds: number | null
    readonly awaitMs: number | null
    readonly devices: readonly {
      readonly name: string
      readonly readAwaitMs: number | null
      readonly writeAwaitMs: number | null
      readonly utilPercent: number
    }[]
  }
  readonly accounts: readonly {
    readonly username: string
    readonly uid: number
    readonly readBytesPerSec: number
    readonly writeBytesPerSec: number
    readonly readIops: number
    readonly writeIops: number
    readonly cpuPercent: number
    readonly memoryCurrentBytes: number
    readonly memoryLimitMb: number | 'unlimited'
    readonly pidsCurrent: number
    readonly pidsLimit: number | 'unlimited'
    readonly statusLevel: 'ok' | 'warn' | 'critical'
  }[]
  readonly unmeasuredAccounts: number
}

export type LimitResource =
  | 'cpu'
  | 'memory'
  | 'processes'
  | 'io-read-bps'
  | 'io-write-bps'
  | 'io-read-iops'
  | 'io-write-iops'
  | 'disk'

export interface AccountLimitRow {
  readonly id: LimitResource
  readonly limit: number | 'unlimited' | null
  readonly enforced: string | null
  readonly enforcement: 'match' | 'drift' | 'unavailable'
  readonly usage: number | null
  readonly percent: number | null
  readonly usageState: 'ok' | 'high' | 'unlimited' | 'unavailable'
}

export interface AccountLimits {
  readonly username: string
  readonly status: 'active' | 'suspended' | 'terminating'
  readonly plan: string | null
  readonly slice: 'read' | 'not-active' | 'unavailable'
  readonly quota: 'read' | 'unavailable'
  readonly high: number
  readonly drift: number
  readonly unavailable: number
  readonly rows: readonly AccountLimitRow[]
}

export interface ServerLimitsReport {
  readonly observedAt: string
  readonly host: 'read' | 'unavailable'
  readonly highPercent: number
  readonly sample: { readonly state: 'read' | 'unavailable'; readonly observedAt: string | null; readonly reason: string | null }
  readonly accounts: readonly AccountLimits[]
  readonly pending: readonly string[]
  readonly truncated: boolean
}

export interface ProcessView {
  readonly pid: number
  readonly ppid: number
  readonly uid: number
  readonly user: string
  readonly cpuPercent: number
  readonly memoryPercent: number
  readonly rssBytes: number
  readonly elapsedSeconds: number
  readonly startedAt: string
  readonly stat: string
  readonly comm: string
  readonly account: string | null
  readonly protection: 'init' | 'kernel' | 'agent' | 'root' | 'panel' | 'protected-command' | null
}

export interface ProcessObservation {
  readonly state: 'read' | 'unavailable'
  readonly observedAt: string
  readonly total: number
  readonly truncated: boolean
  readonly items: readonly ProcessView[]
  readonly accounts: readonly {
    readonly username: string
    readonly processes: number
    readonly cpuPercent: number
    readonly rssBytes: number
  }[]
  readonly reason?: string
}

export interface DiskObservation {
  readonly observedAt: string
  readonly filesystems: {
    readonly state: 'read' | 'unavailable'
    readonly inodes: 'read' | 'unavailable'
    readonly reason?: string
    readonly items: readonly {
      readonly filesystem: string
      readonly type: string
      readonly mount: string
      readonly totalBytes: number
      readonly usedBytes: number
      readonly availableBytes: number
      readonly inodes: { readonly total: number; readonly used: number; readonly free: number } | null
    }[]
  }
  readonly accounts: {
    readonly state: 'read' | 'unavailable'
    readonly source: 'repquota'
    readonly mount: string | null
    readonly reason?: string
    readonly items: readonly {
      readonly username: string
      readonly usedBytes: number | null
      readonly limitBytes: number | null
    }[]
  }
}

export interface LogObservation {
  readonly state: 'read' | 'unavailable'
  readonly unit: string
  readonly lines: number
  readonly since: string | null
  readonly priority: number | null
  readonly observedAt: string
  readonly order: 'newest-first'
  readonly truncated: boolean
  readonly reason?: string
  readonly items: readonly {
    readonly at: string
    readonly priority: number | null
    readonly unit: string | null
    readonly pid: number | null
    readonly message: string | null
    readonly messageTruncated: boolean
  }[]
}

export interface DatabaseLogView {
  readonly engine: 'mariadb' | 'postgresql'
  readonly log: 'slow' | 'error'
  readonly state: 'read' | 'unavailable'
  readonly reason: string | null
  readonly observedAt: string
  readonly source: 'file' | 'journal' | null
  readonly path: string | null
  readonly sizeBytes: number | null
  readonly truncated: boolean
  readonly recording: { readonly slowQueryLog: boolean; readonly longQueryTime: number | null } | null
  readonly entries: readonly {
    readonly at: string | null
    readonly level?: 'error' | 'warning' | 'note' | null
    readonly message?: string
    readonly user?: string | null
    readonly schema?: string | null
    readonly queryTime?: number | null
    readonly sql?: string
  }[]
}

export interface LogSecurityReport {
  readonly site: string
  readonly observedAt: string
  readonly scan: {
    readonly fileExists: boolean
    readonly sizeBytes: number
    readonly scannedBytes: number
    readonly complete: boolean
    readonly requests: number
    readonly unparsed: number
    readonly flagged: number
  }
  readonly findings: readonly {
    readonly type: string
    readonly count: number
    readonly clients: number
    readonly samples: readonly { readonly time: string; readonly ip: string; readonly method: string; readonly uri: string; readonly status: number }[]
  }[]
  readonly topClients: readonly { readonly ip: string; readonly requests: number }[]
}

export interface HostInfoPayload {
  readonly load?: { readonly load1: number; readonly load5: number; readonly load15: number }
  readonly memory?: { readonly totalBytes: number; readonly availableBytes: number }
  readonly disk?: { readonly filesystem: string; readonly mount: string; readonly totalBytes: number; readonly usedBytes: number; readonly availableBytes: number }
  readonly disks?: readonly {
    readonly filesystem: string
    readonly mount: string
    readonly totalBytes: number
    readonly usedBytes: number
    readonly availableBytes: number
    readonly inodes?: { readonly total: number; readonly used: number; readonly free: number } | null
  }[]
  readonly inodes?: { readonly filesystem: string; readonly mount: string; readonly total: number; readonly used: number }
  readonly homeOnRoot?: boolean
  readonly identity?: {
    readonly hostname?: string
    readonly system?: string
    readonly kernel?: string
    readonly uptimeSeconds?: number
    readonly cores?: number
    readonly model?: string
    readonly engine?: string
    readonly version?: string
    readonly panelDomain?: string
    readonly enforcedLimits?: { readonly cpu: boolean; readonly memory: boolean; readonly io: boolean; readonly pids: boolean }
    readonly observedLimits?: HostLimitObservation
  }
  readonly certificates?: readonly OverviewCertificateRow[]
  readonly sampledAt?: string
  readonly configChecks?: {
    readonly nginx?: { readonly ok: boolean; readonly at: string }
    readonly apache?: { readonly ok: boolean; readonly at: string }
  }
}

export interface BenchmarkResult {
  readonly startedAt: string
  readonly finishedAt: string
  readonly state: 'measured' | 'partial' | 'unavailable'
  readonly cpuBytesPerSecond: number | null
  readonly diskWriteBytesPerSecond: number | null
  readonly diskReadBytesPerSecond: number | null
  readonly cleanup: 'verified' | 'unknown'
  readonly network: 'not_measured'
}

export interface BenchmarkView {
  readonly history: { readonly state: 'read' | 'unavailable'; readonly results: readonly BenchmarkResult[] }
  readonly jobsAvailable: boolean
  readonly limits: { readonly cpuSeconds: 5; readonly diskBytes: 67108864; readonly maxRuntimeSeconds: 60 }
  readonly network: 'not_measured'
}
