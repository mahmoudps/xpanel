import { SERVICE_MANAGER_SYSTEMCTL, serviceManagerShow } from './service-manager-command.ts'

/**
 * Optional shared add-on services. Units are fixed here; systemctl(1) start/stop/restart take one
 * literal unit after `--`. Packages come only from the shipped software center catalog (componentId);
 * null means no reviewed distribution package exists for that service.
 */
export type SwAddonServiceId = 'memcached' | 'rabbitmq' | 'elasticsearch' | 'opensearch'
export type SwAddonAction = 'start' | 'stop' | 'restart'
export interface SwAddonService { id: SwAddonServiceId; kind: 'cache' | 'broker' | 'search'; name: string; unit: string; componentId: string | null }
export const SW_ADDON_SERVICES: readonly SwAddonService[] = Object.freeze([
  { id: 'memcached', kind: 'cache', name: 'Memcached', unit: 'memcached.service', componentId: 'memcached' },
  { id: 'rabbitmq', kind: 'broker', name: 'RabbitMQ', unit: 'rabbitmq-server.service', componentId: 'rabbitmq' },
  { id: 'elasticsearch', kind: 'search', name: 'Elasticsearch', unit: 'elasticsearch.service', componentId: null },
  { id: 'opensearch', kind: 'search', name: 'OpenSearch', unit: 'opensearch.service', componentId: null },
] as const)
export const isSwAddonAction = (value: unknown): value is SwAddonAction => value === 'start' || value === 'stop' || value === 'restart'
export const swAddonService = (id: unknown): SwAddonService | null => SW_ADDON_SERVICES.find(item => item.id === id) ?? null
/** Read uses the already reviewed service-manager show grammar. */
export const swAddonShowArgv = (service: SwAddonService): string[] => serviceManagerShow(service.unit)
export function swAddonActionArgv(action: SwAddonAction, service: SwAddonService): string[] {
  if (!isSwAddonAction(action) || !SW_ADDON_SERVICES.includes(service)) throw new Error('unsupported_addon_action')
  return [SERVICE_MANAGER_SYSTEMCTL, action, '--', service.unit]
}
export function isSwAddonServiceCommand(argv: readonly unknown[]): boolean {
  if (!Array.isArray(argv) || argv.some(value => typeof value !== 'string')) return false
  return SW_ADDON_SERVICES.some(service =>
    (['start', 'stop', 'restart'] as const).some(action => {
      const expected = swAddonActionArgv(action, service)
      return expected.length === argv.length && expected.every((value, index) => value === argv[index])
    }) || (() => {
      const verify = swAddonVerifyShowArgv(service)
      return verify.length === argv.length && verify.every((value, index) => value === argv[index])
    })(),
  )
}

export type AddonBindAddress = '127.0.0.1' | '::1' | '0.0.0.0'
export type AddonOsFamily = 'debian' | 'rhel'
export interface AddonDropInConfig {
  serviceId: SwAddonServiceId
  memoryLimitMb: number
  bindAddress: AddonBindAddress
  maxConnections: number | null
}
export function validateAddonDropInConfig(cfg: AddonDropInConfig): string | null {
  if (cfg.maxConnections !== null && cfg.serviceId !== 'memcached') {
    return 'maxConnections is only supported for memcached'
  }
  if ((cfg.serviceId === 'elasticsearch' || cfg.serviceId === 'opensearch') && cfg.bindAddress === '0.0.0.0') {
    return '0.0.0.0 bind address is not managed via systemd drop-in for search services; choose a loopback bind address'
  }
  return null
}
export function renderAddonDropIn(unit: string, cfg: AddonDropInConfig, osFamily: AddonOsFamily = 'debian'): { dropInPath: string; previewText: string } {
  const dropInPath = `/etc/systemd/system/${unit}.d/xpanel-limits.conf`
  const lines = [
    `# Managed drop-in for ${unit}`,
    '[Service]',
    `MemoryMax=${cfg.memoryLimitMb}M`,
  ]
  if (cfg.bindAddress === '127.0.0.1' || cfg.bindAddress === '::1') {
    lines.push('IPAddressDeny=any')
    lines.push(`IPAddressAllow=${cfg.bindAddress === '127.0.0.1' ? '127.0.0.1/32' : '::1/128'}`)
  }
  if (cfg.serviceId === 'memcached') {
    const user = osFamily === 'rhel' ? 'memcached' : 'memcache'
    const maxConn = cfg.maxConnections ?? 1024
    lines.push('ExecStart=')
    lines.push(`ExecStart=/usr/bin/memcached -p 11211 -u ${user} -m ${cfg.memoryLimitMb} -l ${cfg.bindAddress} -c ${maxConn}`)
  } else if (cfg.serviceId === 'rabbitmq') {
    lines.push(`Environment="RABBITMQ_NODE_IP_ADDRESS=${cfg.bindAddress}"`)
  }
  return { dropInPath, previewText: lines.join('\n') }
}
export const swAddonVerifyShowArgv = (service: SwAddonService): string[] => [
  SERVICE_MANAGER_SYSTEMCTL,
  'show',
  '--no-pager',
  '--property=LoadState,ActiveState,MemoryMax,IPAddressDeny,IPAddressAllow,ExecStart,Environment',
  '--',
  service.unit,
]
export function verifyAddonDropInShow(stdout: string, cfg: AddonDropInConfig): { ok: true } | { ok: false; reason: string } {
  const props = new Map<string, string>()
  for (const rawLine of stdout.split(/\r?\n/)) {
    const idx = rawLine.indexOf('=')
    if (idx <= 0) continue
    const key = rawLine.slice(0, idx)
    const val = rawLine.slice(idx + 1)
    props.set(key, props.has(key) ? `${props.get(key)}\n${val}` : val)
  }
  const expectedMemoryBytes = String(cfg.memoryLimitMb * 1024 * 1024)
  if ((props.get('MemoryMax') ?? '').trim() !== expectedMemoryBytes) {
    return { ok: false, reason: 'addon_verify_memory_max_mismatch' }
  }
  if (cfg.bindAddress === '127.0.0.1' || cfg.bindAddress === '::1') {
    const deny = (props.get('IPAddressDeny') ?? '').trim()
    if (deny !== 'any' && !(deny.includes('0.0.0.0/0') && deny.includes('::/0'))) {
      return { ok: false, reason: 'addon_verify_ip_deny_mismatch' }
    }
    const allow = (props.get('IPAddressAllow') ?? '').trim()
    if (!allow.includes(cfg.bindAddress) && !allow.includes('localhost')) {
      return { ok: false, reason: 'addon_verify_ip_allow_mismatch' }
    }
  }
  if (cfg.serviceId === 'memcached') {
    const execStart = props.get('ExecStart') ?? ''
    const maxConn = cfg.maxConnections ?? 1024
    if (!execStart.includes(`-m ${cfg.memoryLimitMb}`) || !execStart.includes(`-l ${cfg.bindAddress}`) || !execStart.includes(`-c ${maxConn}`)) {
      return { ok: false, reason: 'addon_verify_exec_start_mismatch' }
    }
  } else if (cfg.serviceId === 'rabbitmq') {
    const env = props.get('Environment') ?? ''
    if (!env.includes(`RABBITMQ_NODE_IP_ADDRESS=${cfg.bindAddress}`)) {
      return { ok: false, reason: 'addon_verify_env_mismatch' }
    }
  }
  return { ok: true }
}

export interface SwAddonServiceRow { id: SwAddonServiceId; unit: string; componentId: string | null; state: 'read' | 'unavailable'; load: string | null; active: string | null; sub: string | null; boot: string | null; revision: string | null }
export interface SwAddonServicesView { scope: 'host-addon-services'; state: 'read' | 'unavailable'; reason: null | 'unsupported-host'; observedAt: string; services: SwAddonServiceRow[]; actions: { control: boolean; configure: false } }

/** Strict public view grammar shared by API and browser; self-contained for serialization. */
export function readSwAddonServicesView(value: unknown): SwAddonServicesView {
  const bad = (): never => { throw new Error('invalid_addon_view') }
  const object = (item: unknown): item is Record<string, any> => !!item && typeof item === 'object' && !Array.isArray(item)
  const keys = (item: Record<string, unknown>, list: string[]): boolean => Object.keys(item).sort().join() === [...list].sort().join()
  const fixed: Record<string, [string, string | null]> = { memcached: ['memcached.service', 'memcached'], rabbitmq: ['rabbitmq-server.service', 'rabbitmq'], elasticsearch: ['elasticsearch.service', null], opensearch: ['opensearch.service', null] }
  const token = (item: unknown): boolean => item === null || typeof item === 'string' && /^[a-z][a-z0-9-]{0,63}$/.test(item)
  if (!object(value) || !keys(value, ['scope', 'state', 'reason', 'observedAt', 'services', 'actions']) || value.scope !== 'host-addon-services' || !['read', 'unavailable'].includes(value.state) || ![null, 'unsupported-host'].includes(value.reason) || (value.state === 'read') !== (value.reason === null)
    || typeof value.observedAt !== 'string' || !/^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d{3}Z$/.test(value.observedAt) || !Number.isFinite(Date.parse(value.observedAt)) || !object(value.actions) || !keys(value.actions, ['control', 'configure']) || typeof value.actions.control !== 'boolean' || value.actions.configure !== false
    || value.actions.control && value.state !== 'read' || !Array.isArray(value.services) || value.services.length !== (value.state === 'read' ? 4 : 0)) return bad()
  const services = value.services.map((raw: unknown, index: number) => {
    const id = Object.keys(fixed)[index]! as SwAddonServiceId
    if (!object(raw) || !keys(raw, ['id', 'unit', 'componentId', 'state', 'load', 'active', 'sub', 'boot', 'revision']) || raw.id !== id || raw.unit !== fixed[id]![0] || raw.componentId !== fixed[id]![1] || !['read', 'unavailable'].includes(raw.state)
      || ![raw.load, raw.active, raw.sub, raw.boot].every(token) || !(raw.revision === null || typeof raw.revision === 'string' && /^[0-9a-f]{64}$/.test(raw.revision)) || (raw.state === 'read') !== (raw.revision !== null && raw.load !== null && raw.active !== null && raw.sub !== null)
      || raw.state === 'unavailable' && [raw.load, raw.active, raw.sub, raw.boot].some(item => item !== null)) return bad()
    return { id, unit: raw.unit, componentId: raw.componentId, state: raw.state, load: raw.load, active: raw.active, sub: raw.sub, boot: raw.boot, revision: raw.revision }
  })
  return { scope: 'host-addon-services', state: value.state, reason: value.reason, observedAt: value.observedAt, services, actions: { control: value.actions.control, configure: false } }
}
