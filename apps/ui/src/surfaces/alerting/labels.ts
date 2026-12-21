import type { StatusTone } from '../../components/StatusBadge.tsx'
import type { AlertSeverity, AlertState, DeliveryResult } from './types.ts'

type Translate = (key: string, vars?: Record<string, string | number>) => string

export const severityTone: Readonly<Record<AlertSeverity, StatusTone>> = {
  info: 'info',
  warning: 'warn',
  critical: 'bad',
}

export const stateTone: Readonly<Record<AlertState, StatusTone>> = {
  firing: 'bad',
  acknowledged: 'warn',
  resolved: 'ok',
}

export const resultTone: Readonly<Record<DeliveryResult, StatusTone>> = {
  sent: 'ok',
  failed: 'warn',
  gave_up: 'bad',
  held: 'info',
  not_configured: 'neutral',
}

/** The rule's title; an id the catalog does not know stays as written. */
export function ruleTitle(t: Translate, id: string | null): string {
  if (!id) return t('alerting.rule.summary')
  const key = `alerting.rule.${id}`
  const title = t(key)
  return title === key ? id : title
}

export function ruleDescription(t: Translate, id: string): string {
  const key = `alerting.ruleHelp.${id}`
  const text = t(key)
  return text === key ? '' : text
}

/** A delivery error code in words, with the HTTP status the receiver answered when there was one. */
export function deliveryError(t: Translate, code: string | null, status: number | null): string {
  if (!code) return ''
  const key = `alerting.error.${code}`
  const text = t(key)
  const words = text === key ? code : text
  return status ? t('alerting.error.withStatus', { error: words, status }) : words
}

/** The unit a threshold is measured in. */
export function unitLabel(t: Translate, unit: string): string {
  const key = `alerting.unit.${unit}`
  const text = t(key)
  return text === key ? unit : text
}

export function lines(raw: string): string[] {
  return raw
    .split(/[\n,]/)
    .map(s => s.trim())
    .filter(Boolean)
}
