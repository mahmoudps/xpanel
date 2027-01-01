import { loadNamespace } from '../../lib/i18n.tsx'
import { deliveryError } from './labels.ts'
import type { ChannelType } from './types.ts'

await loadNamespace('alertChannels')

type Translate = Parameters<typeof deliveryError>[0]

export function channelTypeLabel(t: Translate, type: ChannelType): string {
  return t(`alertChannels.type.${type}`)
}

export function channelHelp(t: Translate, type: ChannelType): string {
  return t(`alertChannels.help.${type}`)
}

export function secretLabel(t: Translate, field: string): string {
  return t(`alertChannels.secretField.${field}`)
}

/** Why a message was not sent, in words. */
export function sendError(t: Translate, code: string | null, status: number | null): string {
  const key = `alertChannels.error.${code}`
  const words = t(key)
  return words === key ? deliveryError(t, code, status) : words
}
