import { loadNamespace, translate } from '../../../lib/i18n.tsx'
import type { LocaleCode } from '../../../lib/types.ts'
import type { ServerHealthCheckId } from './types.ts'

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
  }
  return translate(locale, labels[id])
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
