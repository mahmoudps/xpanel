import type { HostLimitObservation } from './types.ts'

export interface DashboardHostSample {
  hostname?: string
  load1?: number
  load5?: number
  load15?: number
  cores?: number
  cpuModel?: string
  memory?: { totalBytes: number; availableBytes: number }
  disk?: { mount: string; totalBytes: number; usedBytes: number; availableBytes: number }
  inodes?: { mount: string; total: number; used: number; homeOnRoot?: boolean }
  system?: string
  kernel?: string
  uptimeSeconds?: number
  engine?: string
  panelVersion?: string
  panelDomain?: string
  sampledAt?: string
  nginxTest?: { ok: boolean; at: string }
  apacheTest?: { ok: boolean; at: string }
  enforcedLimits?: { cpu: boolean; memory: boolean; io: boolean; pids: boolean }
  observedLimits?: HostLimitObservation
}

export interface MappedHostService {
  name: string
  unit: string
  version: string
  active: boolean
  enabled: boolean | null
  rssMb: number | null
  role: string
  installed: boolean
  checked: boolean
}

const agentRecord = (value: unknown): Record<string, unknown> | null =>
  value !== null && typeof value === 'object' ? value as Record<string, unknown> : null

const agentNumber = (record: Record<string, unknown> | null, key: string): number | undefined => {
  const value = record?.[key]
  return typeof value === 'number' && Number.isFinite(value) && value >= 0 ? value : undefined
}

const agentText = (record: Record<string, unknown> | null, key: string): string | undefined => {
  const value = record?.[key]
  return typeof value === 'string' && value.length > 0 && value.length <= 200 && !/[\u0000-\u001f\u007f]/.test(value) ? value : undefined
}

/** Copies `GET /host/info` into the dashboard sample. A missing object stays empty. */
export const mapAgentHostInfo = (info: unknown): DashboardHostSample | null => {
  const record = agentRecord(info)
  if (!record) return null
  const load = agentRecord(record.load)
  const memory = agentRecord(record.memory)
  const disk = agentRecord(record.disk)
  const inodes = agentRecord(record.inodes)
  const identity = agentRecord(record.identity)
  const totalBytes = agentNumber(memory, 'totalBytes')
  const availableBytes = agentNumber(memory, 'availableBytes')
  const diskTotal = agentNumber(disk, 'totalBytes')
  const diskUsed = agentNumber(disk, 'usedBytes')
  const diskFree = agentNumber(disk, 'availableBytes')
  const inodeTotal = agentNumber(inodes, 'total')
  const inodeUsed = agentNumber(inodes, 'used')
  const inodeMount = agentText(inodes, 'mount')
  const uptimeRaw = identity?.uptimeSeconds
  const uptimeSeconds = typeof uptimeRaw === 'number' && Number.isFinite(uptimeRaw) && uptimeRaw >= 0 ? Math.floor(uptimeRaw) : undefined
  const coresRaw = identity?.cores
  const cores = typeof coresRaw === 'number' && Number.isInteger(coresRaw) && coresRaw >= 1 && coresRaw <= 4096 ? coresRaw : undefined
  const homeOnRoot = record.homeOnRoot === true || inodeMount === '/'
  const configChecks = agentRecord(record.configChecks)
  const configCheck = (name: string): { ok: boolean; at: string } | undefined => {
    const check = agentRecord(configChecks?.[name])
    const at = agentText(check, 'at')
    if (!check || typeof check.ok !== 'boolean' || !at || Number.isNaN(Date.parse(at))) return undefined
    return { ok: check.ok, at }
  }
  const sampledAt = agentText(record, 'sampledAt')
  const nginxTest = configCheck('nginx')
  const apacheTest = configCheck('apache')
  const limits = agentRecord(identity?.enforcedLimits)
  const limitFlag = (key: string): boolean | undefined => typeof limits?.[key] === 'boolean' ? limits[key] as boolean : undefined
  const cpuEnforced = limitFlag('cpu')
  const memoryEnforced = limitFlag('memory')
  const ioEnforced = limitFlag('io')
  const pidsEnforced = limitFlag('pids')
  const enforcedLimits = cpuEnforced !== undefined && memoryEnforced !== undefined && ioEnforced !== undefined && pidsEnforced !== undefined
    ? { cpu: cpuEnforced, memory: memoryEnforced, io: ioEnforced, pids: pidsEnforced }
    : undefined
  const observed = agentRecord(identity?.observedLimits)
  const checked = agentNumber(observed, 'checkedAccounts'), unread = agentNumber(observed, 'unavailableAccounts')
  const gapKeys = new Set(['memory', 'pids', 'io', 'cpu', 'disk'])
  const gaps = Array.isArray(observed?.gaps) && observed.gaps.every(value => typeof value === 'string' && gapKeys.has(value)) ? observed.gaps as HostLimitObservation['gaps'] : undefined
  const status = observed?.status
  const observedLimits: HostLimitObservation | undefined = checked !== undefined && unread !== undefined && Number.isSafeInteger(checked) && Number.isSafeInteger(unread) && checked >= 0 && unread >= 0 && gaps
    && (status === 'unavailable' || (checked > 0 && unread === 0 && (status === 'verified' && gaps.length === 0 || status === 'gaps' && gaps.length > 0)))
    ? { status, checkedAccounts: checked, unavailableAccounts: unread, gaps } : undefined
  return {
    ...(agentNumber(load, 'load1') !== undefined ? { load1: agentNumber(load, 'load1') } : {}),
    ...(agentNumber(load, 'load5') !== undefined ? { load5: agentNumber(load, 'load5') } : {}),
    ...(agentNumber(load, 'load15') !== undefined ? { load15: agentNumber(load, 'load15') } : {}),
    ...(totalBytes !== undefined && availableBytes !== undefined ? { memory: { totalBytes, availableBytes } } : {}),
    ...(typeof disk?.mount === 'string' && disk.mount.startsWith('/') && disk.mount.length <= 200 && diskTotal !== undefined && diskUsed !== undefined && diskFree !== undefined
      ? { disk: { mount: disk.mount, totalBytes: diskTotal, usedBytes: diskUsed, availableBytes: diskFree } }
      : {}),
    ...(inodeMount && inodeMount.startsWith('/') && inodeTotal !== undefined && inodeUsed !== undefined && Number.isSafeInteger(inodeTotal) && Number.isSafeInteger(inodeUsed) && inodeUsed <= inodeTotal
      ? { inodes: { mount: inodeMount, total: inodeTotal, used: inodeUsed, ...(homeOnRoot ? { homeOnRoot: true } : {}) } }
      : {}),
    ...(agentText(identity, 'hostname') ? { hostname: agentText(identity, 'hostname') } : {}),
    ...(cores !== undefined ? { cores } : {}),
    ...(agentText(identity, 'model') ? { cpuModel: agentText(identity, 'model') } : {}),
    ...(agentText(identity, 'system') ? { system: agentText(identity, 'system') } : {}),
    ...(agentText(identity, 'kernel') ? { kernel: agentText(identity, 'kernel') } : {}),
    ...(uptimeSeconds !== undefined ? { uptimeSeconds } : {}),
    ...(agentText(identity, 'engine') ? { engine: agentText(identity, 'engine') } : {}),
    ...(agentText(identity, 'version') ? { panelVersion: agentText(identity, 'version') } : {}),
    ...(agentText(identity, 'panelDomain') ? { panelDomain: agentText(identity, 'panelDomain') } : {}),
    ...(sampledAt && !Number.isNaN(Date.parse(sampledAt)) ? { sampledAt } : {}),
    ...(nginxTest ? { nginxTest } : {}),
    ...(apacheTest ? { apacheTest } : {}),
    ...(enforcedLimits ? { enforcedLimits } : {}),
    ...(observedLimits ? { observedLimits } : {}),
  }
}

/** Copies `GET /host/services` into dashboard rows. Uninstalled and unchecked rows stay in the list. */
export const mapAgentServices = (payload: unknown): MappedHostService[] | null => {
  const services = agentRecord(payload)?.services
  if (!Array.isArray(services)) return null
  return services.flatMap(row => {
    const service = agentRecord(row)
    if (!service || typeof service.label !== 'string' || service.label.length === 0 || service.label.length > 80) return []
    const state = service.state
    const installed = state === 'active' || state === 'inactive' || state === 'failed'
    const checked = installed || state === 'not-installed'
    return [{
      name: service.label,
      unit: typeof service.unit === 'string' ? service.unit : '',
      version: '',
      active: state === 'active',
      enabled: null,
      rssMb: null,
      role: '',
      installed,
      checked,
    }]
  })
}
