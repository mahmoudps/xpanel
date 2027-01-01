import type { ReactNode } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { describe, expect, it, vi } from 'vitest'
import { ToastProvider } from '../components/Toast.tsx'
import { I18nProvider } from '../lib/i18n.tsx'
import { AlertingWorkspace } from '../surfaces/alerting/AlertingWorkspace.tsx'
import { ChannelsTab } from '../surfaces/alerting/ChannelsTab.tsx'
import { DeliveriesTab } from '../surfaces/alerting/DeliveriesTab.tsx'
import { InboxTab } from '../surfaces/alerting/InboxTab.tsx'
import { deliveryError, lines, ruleTitle } from '../surfaces/alerting/labels.ts'
import type { AlertChannel, AlertsView, ChannelsView, RulesView } from '../surfaces/alerting/types.ts'
import en from '../lib/locales/en.json' with { type: 'json' }

const observation = vi.hoisted(() => ({ data: null as unknown, error: null as Error | null }))
vi.mock('../lib/live-resource.ts', async original => ({
  ...await original<typeof import('../lib/live-resource.ts')>(),
  useLiveResource: () => ({ ...observation, loading: false, stale: false, reload: async () => {} }),
}))

const t = (key: string, vars?: Record<string, string | number>) => {
  let node: unknown = en
  for (const part of key.split('.')) node = (node as Record<string, unknown> | undefined)?.[part]
  if (typeof node !== 'string') return key
  return node.replace(/\{(\w+)\}/g, (_, k: string) => String(vars?.[k] ?? `{${k}}`))
}

const telegram: AlertChannel = {
  id: 'ch_1', name: 'Ops chat', type: 'telegram', settings: { chatId: '-1001234567890' },
  enabled: true, minSeverity: 'warning', categories: ['security', 'monitoring'], escalation: false, accounts: false,
  updatedAt: '2026-12-21T10:00:00.000Z', updatedBy: 'root', configured: false,
  secret: { field: 'botToken', set: false, updatedAt: null, fingerprint: null },
}
const channels: ChannelsView = { channels: [telegram], limit: 10 }
const alerts: AlertsView = {
  alerts: [{
    id: 'al_1', rule: 'ssh-ban', category: 'security', severity: 'warning', state: 'firing',
    account: null, subject: '203.0.113.7', value: null, threshold: null, matches: [], evidence: '',
    count: 3, openedAt: '2026-12-21T09:00:00.000Z', lastSeenAt: '2026-12-21T09:30:00.000Z',
    acknowledgedAt: null, acknowledgedBy: null, resolvedAt: null, resolvedBy: null, reopened: 0,
  }],
  counts: { firing: 1, acknowledged: 0, resolved: 0 },
  evaluatedAt: '2026-12-21T09:30:00.000Z',
}
const rules: RulesView = {
  catalog: [{ id: 'ssh-ban', category: 'security', kind: 'event', severity: 'warning', bound: null, windowMinutes: null, accounts: false, switch: 'rules' }],
  rules: [{ id: 'ssh-ban', enabled: true, threshold: null }],
  state: 'default', updatedAt: null, updatedBy: null, sshLoginAlarm: false, editable: true, evaluatedAt: null,
}

function wrap(node: ReactNode) {
  return renderToStaticMarkup(<I18nProvider><ToastProvider>{node}</ToastProvider></I18nProvider>)
}

describe('alerting', () => {
  it('shows a channel without its token as not configured and never renders a secret field value', () => {
    const html = wrap(<ChannelsTab base="/api/alerting" scope="server" view={channels} onChanged={() => {}} />)
    expect(html).toContain('Ops chat')
    expect(html).toContain('Not configured')
    expect(html).toContain('-1001234567890')
    expect(html).toContain('dir="ltr"')
    expect(html).toContain('1 of 10 channels')
  })

  it('lists the open alert with its count in the inbox and offers evaluation only to root', () => {
    Object.assign(observation, { data: { alerts, rules, policy: { quiet: null, escalateAfterMinutes: null, muted: [] }, channels, deliveries: { entries: [], pending: 0, held: 0 } } })
    const root = wrap(<AlertingWorkspace scope="server" title="Alerts" breadcrumbs={[{ label: 'Alerts' }]} />)
    expect(root).toContain('Inbox (1)')
    expect(root).toContain('SSH address banned')
    expect(root).toContain('Evaluate now')
    expect(root).toContain('Nothing is sent')
    Object.assign(observation, { data: { alerts, rules: { ...rules, editable: false }, policy: { quiet: null, escalateAfterMinutes: null, muted: [] }, channels, deliveries: { entries: [], pending: 0, held: 0 } } })
    const owner = wrap(<AlertingWorkspace scope="account" title="Alerts" breadcrumbs={[{ label: 'Alerts' }]} />)
    expect(owner).not.toContain('Evaluate now')
    expect(owner).toContain('Last check')
  })

  it('offers the owner of a stopped application to start it again, and nobody else', () => {
    const stopped: AlertsView = {
      ...alerts,
      alerts: [{ ...alerts.alerts[0]!, rule: 'account-app', subject: 'app:shop', account: { id: 'a1', username: 'alice' } }],
    }
    const page = (scope: 'account' | 'server') => wrap(<InboxTab base="/api/alerting" scope={scope} view={stopped} onChanged={() => {}} />)
    expect(page('account')).toContain('Application or container stopped')
    expect(page('account')).toContain('Start again')
    expect(page('server')).not.toContain('Start again')
  })

  it('reports a timed-out send as an unknown outcome, never as sent', () => {
    const html = wrap(<DeliveriesTab view={{
      pending: 0, held: 0,
      entries: [{
        at: '2026-12-21T09:31:00.000Z', noticeId: 'n1', kind: 'fired', alertIds: ['al_1'], rule: 'ssh-ban', severity: 'warning',
        channel: 'ch_2', channelType: 'webhook', channelName: 'Hook', to: null, result: 'failed', attempt: 2, error: 'timed_out', status: null,
        providerMessage: null,
      }],
    }} />)
    expect(html).toContain('Failed, will retry')
    expect(html).toContain('the outcome is unknown')
    expect(html).not.toContain('>Sent<')
  })

  it('shows the provider’s own words beside a refusal, isolated as a technical value', () => {
    const html = wrap(<DeliveriesTab view={{
      pending: 0, held: 0,
      entries: [{
        at: '2026-12-21T09:31:00.000Z', noticeId: 'n1', kind: 'fired', alertIds: ['al_1'], rule: 'ssh-ban', severity: 'warning',
        channel: 'ch_1', channelType: 'telegram', channelName: 'Ops chat', to: null, result: 'gave_up', attempt: 1,
        error: 'rejected_status', status: 400, providerMessage: 'Bad Request: chat not found',
      }],
    }} />)
    expect(html).toContain('the receiver rejected the message (HTTP 400)')
    expect(html).toContain('Provider said: <bdi dir="ltr">Bad Request: chat not found</bdi>')
    expect(deliveryError(t, 'mail_refused', null)).toBe('the local mail server did not accept the message')
  })

  it('never shows a Slack or Discord address, which is the channel’s secret', () => {
    const slack: AlertChannel = {
      ...telegram, id: 'ch_3', name: 'Team Slack', type: 'slack', settings: {}, configured: true,
      secret: { field: 'webhookUrl', set: true, updatedAt: '2026-12-21T10:00:00.000Z', fingerprint: null },
    }
    const html = wrap(<ChannelsTab base="/api/alerting" scope="server" view={{ channels: [slack], limit: 10 }} onChanged={() => {}} />)
    expect(html).toContain('Team Slack')
    expect(html).toContain('Webhook address')
    expect(html).toContain('Ready')
    expect(html).not.toContain('Sends to')
    expect(html).not.toContain('hooks.slack.com')
  })

  it('shows an ntfy topic and the browsers of a channel, and says in words why one no longer receives', () => {
    const ntfy: AlertChannel = {
      ...telegram, id: 'ch_4', name: 'Phone', type: 'ntfy', settings: { server: 'https://ntfy.sh', topic: 'ops-7f3k' }, configured: true,
      secret: { field: 'accessToken', set: false, updatedAt: null, fingerprint: null },
    }
    const browser: AlertChannel = {
      ...telegram, id: 'ch_5', name: 'Office', type: 'browser', configured: true, secret: null,
      settings: { browsers: [{ id: 'br_1', label: 'Firefox · Linux', addedBy: 'root', addedAt: '2026-12-21T10:00:00.000Z' }] },
    }
    const html = wrap(<ChannelsTab base="/api/alerting" scope="server" view={{ channels: [ntfy, browser], limit: 10 }} onChanged={() => {}} />)
    expect(html.replaceAll('<wbr/>', '')).toContain('https://ntfy.sh/ops-7f3k')
    expect(html).toContain('Access token')
    expect(html).toContain('Browser notification')
    expect(html).toContain('Firefox · Linux')
    const log = wrap(<DeliveriesTab view={{
      pending: 0, held: 0,
      entries: [{
        at: '2026-12-21T09:31:00.000Z', noticeId: 'n1', kind: 'fired', alertIds: ['al_1'], rule: 'ssh-ban', severity: 'warning',
        channel: 'ch_5', channelType: 'browser', channelName: 'Office', to: 'Firefox · Linux', result: 'gave_up', attempt: 1,
        error: 'browser_gone', status: 410, providerMessage: null,
      }],
    }} />)
    expect(log).toContain('the browser ended its subscription, so it was removed from the channel')
  })

  it('names rules, errors and recipient lists from the catalog', () => {
    expect(ruleTitle(t, 'malware-found')).toBe('Malware found')
    expect(ruleTitle(t, 'unknown-rule')).toBe('unknown-rule')
    expect(ruleTitle(t, null)).toBe('Summary')
    expect(deliveryError(t, 'rejected_status', 503)).toBe('the receiver rejected the message (HTTP 503)')
    expect(lines('a@example.com\n b@example.com, ,c@example.com')).toEqual(['a@example.com', 'b@example.com', 'c@example.com'])
  })
})
