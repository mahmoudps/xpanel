export type AlertSeverity = 'info' | 'warning' | 'critical'
export type AlertCategory = 'security' | 'monitoring'
export type AlertState = 'firing' | 'acknowledged' | 'resolved'
export type ChannelType = 'email' | 'telegram' | 'sms' | 'webhook' | 'slack' | 'discord' | 'ntfy' | 'browser'
export type DeliveryResult = 'sent' | 'failed' | 'gave_up' | 'held' | 'not_configured'
export type NoticeKind = 'fired' | 'worsened' | 'reopened' | 'escalated' | 'resolved' | 'digest' | 'test'

/** Who the page acts for: root on the server, a reseller, or an account owner. */
export type AlertingScope = 'server' | 'reseller' | 'account'

export const SEVERITIES: readonly AlertSeverity[] = ['info', 'warning', 'critical']
export const CATEGORIES: readonly AlertCategory[] = ['security', 'monitoring']
export const CHANNEL_TYPES: readonly ChannelType[] = ['email', 'browser', 'ntfy', 'telegram', 'sms', 'slack', 'discord', 'webhook']

export interface AlertItem {
  readonly id: string
  readonly rule: string
  readonly category: AlertCategory
  readonly severity: AlertSeverity
  readonly state: AlertState
  readonly account: { readonly id: string; readonly username: string } | null
  readonly subject: string
  readonly value: number | null
  readonly threshold: number | null
  readonly matches: readonly string[]
  readonly evidence: string
  readonly count: number
  readonly openedAt: string
  readonly lastSeenAt: string
  readonly acknowledgedAt: string | null
  readonly acknowledgedBy: string | null
  readonly resolvedAt: string | null
  readonly resolvedBy: string | null
  readonly reopened: number
}

export interface AlertsView {
  readonly alerts: readonly AlertItem[]
  readonly counts: Readonly<Record<AlertState, number>>
  readonly evaluatedAt: string | null
}

export interface RuleBound {
  readonly unit: string
  readonly direction: 'above' | 'below'
  readonly min: number
  readonly max: number
  readonly decimals: number
  readonly default: number
}

export interface RuleSpec {
  readonly id: string
  readonly category: AlertCategory
  readonly kind: 'condition' | 'event'
  readonly severity: AlertSeverity | null
  readonly bound: RuleBound | null
  readonly windowMinutes: number | null
  readonly accounts: boolean
  readonly switch: 'rules' | 'ssh-login-alarm'
}

export interface AlertRule {
  readonly id: string
  readonly enabled: boolean
  readonly threshold: number | null
  readonly severity?: AlertSeverity | null
}

export interface RulesView {
  readonly catalog: readonly RuleSpec[]
  readonly rules: readonly AlertRule[]
  readonly state: 'saved' | 'default' | 'invalid'
  readonly updatedAt: string | null
  readonly updatedBy: string | null
  readonly sshLoginAlarm: boolean
  readonly editable: boolean
  readonly evaluatedAt: string | null
}

export interface QuietHours {
  readonly start: string
  readonly end: string
  readonly allowCritical: boolean
}

export interface AlertPolicy {
  readonly quiet: QuietHours | null
  readonly escalateAfterMinutes: number | null
  readonly muted: readonly string[]
}

export type SmsProvider =
  | { readonly name: 'twilio'; readonly accountSid: string; readonly from: string }
  | { readonly name: 'http'; readonly url: string }

/** A browser that receives a channel's alerts; where the server reaches it is never shown. */
export interface ChannelBrowser {
  readonly id: string
  readonly label: string
  readonly addedBy: string
  readonly addedAt: string
}

export type ChannelSettings =
  | { readonly type: 'email'; readonly settings: { readonly addresses: readonly string[] } }
  | { readonly type: 'telegram'; readonly settings: { readonly chatId: string } }
  | { readonly type: 'sms'; readonly settings: { readonly provider: SmsProvider; readonly to: readonly string[] } }
  | { readonly type: 'webhook'; readonly settings: { readonly url: string } }
  | { readonly type: 'ntfy'; readonly settings: { readonly server: string; readonly topic: string } }
  | { readonly type: 'browser'; readonly settings: { readonly browsers: readonly ChannelBrowser[] } }
  | { readonly type: 'slack' | 'discord'; readonly settings: Readonly<Record<string, never>> }

export type AlertChannel = ChannelSettings & {
  readonly id: string
  readonly name: string
  readonly enabled: boolean
  readonly minSeverity: AlertSeverity
  readonly categories: readonly AlertCategory[]
  readonly escalation: boolean
  readonly accounts: boolean
  readonly updatedAt: string
  readonly updatedBy: string
  readonly configured: boolean
  readonly secret: {
    readonly field: string
    readonly set: boolean
    readonly updatedAt: string | null
    readonly fingerprint: string | null
  } | null
}

export interface ChannelsView {
  readonly channels: readonly AlertChannel[]
  readonly limit: number
}

export interface TestResult {
  readonly to: string | null
  readonly result: DeliveryResult
  readonly error: string | null
  readonly status: number | null
  /** The provider's own words about a refusal, without the channel's secret. */
  readonly providerMessage: string | null
}

export interface DeliveryEntry {
  readonly at: string
  readonly noticeId: string
  readonly kind: NoticeKind
  readonly alertIds: readonly string[]
  readonly rule: string | null
  readonly severity: AlertSeverity
  readonly channel: string
  readonly channelType: ChannelType
  readonly channelName: string
  readonly to: string | null
  readonly result: DeliveryResult
  readonly attempt: number
  readonly error: string | null
  readonly status: number | null
  /** The provider's own words about a refusal, without the channel's secret. */
  readonly providerMessage: string | null
}

export interface DeliveriesView {
  readonly entries: readonly DeliveryEntry[]
  readonly pending: number
  readonly held: number
}
