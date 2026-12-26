import { diskReservedBytes, formatBytes, formatDateTime, formatNumber, formatPercent } from '../../../lib/formatters.ts'
import { loadNamespace, translate } from '../../../lib/i18n.tsx'
import type { LocaleCode } from '../../../lib/types.ts'
import type { ServerHealthCheck, ServerHealthCheckId, ServerHealthItem } from './types.ts'

await loadNamespace('monitoringLabels')

export function healthCheckLabel(id: ServerHealthCheckId, locale: LocaleCode): string {
  const labels: Record<ServerHealthCheckId, string> = {
    load: 'monitoringLabels.healthChecks.load',
    memory: 'monitoringLabels.healthChecks.memory',
    swap: 'monitoringLabels.healthChecks.swap',
    'disk-space': 'monitoringLabels.healthChecks.diskSpace',
    'disk-inodes': 'monitoringLabels.healthChecks.diskInodes',
    services: 'monitoringLabels.healthChecks.services',
    drift: 'monitoringLabels.healthChecks.drift',
    certificates: 'monitoringLabels.healthChecks.certificates',
    reboot: 'monitoringLabels.healthChecks.reboot',
    bandwidth: 'monitoringLabels.healthChecks.bandwidth',
    separation: 'monitoringLabels.healthChecks.separation',
  }
  return translate(locale, labels[id])
}

export function healthReasonLabel(reason: string, locale: LocaleCode): string {
  return translate(locale, `monitoringLabels.healthReasons.${reason}`)
}

const EVIDENCE: Partial<Record<ServerHealthCheckId, string>> = {
  load: 'load',
  memory: 'memory',
  swap: 'swap',
  'disk-space': 'diskSpace',
  'disk-inodes': 'diskInodes',
  services: 'services',
  drift: 'drift',
  certificates: 'certificates',
  bandwidth: 'bandwidth',
  separation: 'separation',
}

/** Each value keeps its own direction inside an Arabic sentence. */
const isolated = (values: Readonly<Record<string, string>>, locale: LocaleCode): Readonly<Record<string, string>> => locale === 'ar'
  ? Object.fromEntries(Object.entries(values).map(([name, value]) => [name, `\u2068${value}\u2069`]))
  : values

/** What a health check, or one of its items, measured, as a sentence; null when it measured nothing. */
export function healthEvidence(id: ServerHealthCheckId, row: ServerHealthCheck | ServerHealthItem, locale: LocaleCode): string | null {
  const { facts } = row
  const item = 'name' in row
  if (Object.keys(facts).length === 0) return null
  if (item && id === 'services' && row.reason !== 'service_port_held') return typeof facts.unit === 'string' ? facts.unit : null
  const base = EVIDENCE[id]
  if (!base) return null
  let message = item ? `${base}Item` : base
  if (row.reason === 'manifest_missing') message = 'generation'
  if (item && row.reason === 'bandwidth_unread') message = 'bandwidthUnmeasured'
  if (row.reason === 'name_of_server') message = 'separationServer'
  if (row.reason === 'service_open') message = 'separationService'
  if (row.reason === 'service_port_held') message = 'portHeld'

  const values: Record<string, string> = {}
  for (const [name, fact] of Object.entries(facts)) {
    if (name.endsWith('Bytes') && typeof fact === 'number') values[name.slice(0, -5)] = formatBytes(fact, locale)
    else if (name.endsWith('Percent') && typeof fact === 'number') values.percent = formatPercent(fact, locale, 1)
    else if (name === 'notAfter') values.notAfter = formatDateTime(String(fact), locale)
    else if (name === 'autoRenew') values.renewal = translate(locale, fact ? 'common.enabled' : 'common.disabled')
    else if (name === 'mode') values.mode = translate(locale, `monitoringLabels.healthEvidence.bandwidthMode.${fact}`)
    else if (name === 'generation' || name === 'port' || name === 'process') values[name] = String(fact)
    else values[name] = typeof fact === 'number' ? formatNumber(fact, locale, { maximumFractionDigits: 2 }) : String(fact)
  }
  return translate(locale, `monitoringLabels.healthEvidence.${message}`, isolated(values, locale))
}

/** `44.0 GiB used, 98.9 GiB free, 7.0 GiB kept for root`: the three parts a file system's size is made of. */
export function diskSplit(disk: { readonly totalBytes: number; readonly usedBytes: number; readonly availableBytes: number }, locale: LocaleCode): string {
  const reserved = diskReservedBytes(disk)
  return translate(locale, reserved > 0 ? 'monitoringLabels.disk.freeAndReserved' : 'monitoringLabels.disk.free', isolated({
    free: formatBytes(disk.availableBytes, locale),
    reserved: formatBytes(reserved, locale),
  }, locale))
}

export function healthStateBadge(state: 'ok' | 'warning' | 'problem' | 'unavailable', locale: LocaleCode): {
  readonly tone: 'ok' | 'warn' | 'bad' | 'neutral'
  readonly label: string
} {
  switch (state) {
    case 'ok':
      return { tone: 'ok', label: translate(locale, 'monitoringLabels.healthStates.ok') }
    case 'warning':
      return { tone: 'warn', label: translate(locale, 'monitoringLabels.healthStates.warning') }
    case 'problem':
      return { tone: 'bad', label: translate(locale, 'monitoringLabels.healthStates.problem') }
    default:
      return { tone: 'neutral', label: translate(locale, 'monitoringLabels.healthStates.unavailable') }
  }
}

export function jobStatusBadge(status: 'queued' | 'running' | 'succeeded' | 'failed' | 'cancelled', locale: LocaleCode): {
  readonly tone: 'ok' | 'warn' | 'bad' | 'info' | 'neutral'
  readonly label: string
} {
  switch (status) {
    case 'queued':
      return { tone: 'neutral', label: translate(locale, 'monitoringLabels.jobStatuses.queued') }
    case 'running':
      return { tone: 'info', label: translate(locale, 'monitoringLabels.jobStatuses.running') }
    case 'succeeded':
      return { tone: 'ok', label: translate(locale, 'monitoringLabels.jobStatuses.succeeded') }
    case 'failed':
      return { tone: 'bad', label: translate(locale, 'monitoringLabels.jobStatuses.failed') }
    case 'cancelled':
      return { tone: 'warn', label: translate(locale, 'monitoringLabels.jobStatuses.cancelled') }
  }
}
