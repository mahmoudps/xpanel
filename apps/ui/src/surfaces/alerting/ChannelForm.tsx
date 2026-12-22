import { useEffect, useState } from 'react'
import { Button } from '../../components/Button.tsx'
import { Form } from '../../components/Form.tsx'
import { Drawer } from '../../components/Drawer.tsx'
import { Field } from '../../components/Field.tsx'
import { Input } from '../../components/Input.tsx'
import { Select } from '../../components/Select.tsx'
import { Switch } from '../../components/Switch.tsx'
import { useToast } from '../../components/Toast.tsx'
import { ApiError, apiPost, apiPut } from '../../lib/api-client.ts'
import { useI18n } from '../../lib/i18n.tsx'
import { lines } from './labels.ts'
import {
  CATEGORIES,
  CHANNEL_TYPES,
  SEVERITIES,
  type AlertCategory,
  type AlertChannel,
  type AlertingScope,
  type AlertSeverity,
  type ChannelType,
} from './types.ts'

interface Draft {
  type: ChannelType
  name: string
  enabled: boolean
  minSeverity: AlertSeverity
  categories: AlertCategory[]
  accounts: boolean
  escalation: boolean
  addresses: string
  chatId: string
  provider: 'twilio' | 'http'
  accountSid: string
  from: string
  gatewayUrl: string
  numbers: string
  url: string
  secret: string
  clearSecret: boolean
}

function draftOf(c: AlertChannel | null): Draft {
  const empty: Draft = {
    type: 'email', name: '', enabled: true, minSeverity: 'warning', categories: [...CATEGORIES],
    accounts: false, escalation: false, addresses: '', chatId: '', provider: 'twilio', accountSid: '',
    from: '', gatewayUrl: '', numbers: '', url: '', secret: '', clearSecret: false,
  }
  if (!c) return empty
  const base = { ...empty, type: c.type, name: c.name, enabled: c.enabled, minSeverity: c.minSeverity,
    categories: [...c.categories], accounts: c.accounts, escalation: c.escalation }
  switch (c.type) {
    case 'email': return { ...base, addresses: c.settings.addresses.join('\n') }
    case 'telegram': return { ...base, chatId: c.settings.chatId }
    case 'webhook': return { ...base, url: c.settings.url }
    case 'slack':
    case 'discord': return base
    case 'sms': {
      const p = c.settings.provider
      return {
        ...base,
        numbers: c.settings.to.join('\n'),
        provider: p.name,
        accountSid: p.name === 'twilio' ? p.accountSid : '',
        from: p.name === 'twilio' ? p.from : '',
        gatewayUrl: p.name === 'http' ? p.url : '',
      }
    }
  }
}

function settingsOf(d: Draft): Record<string, unknown> {
  switch (d.type) {
    case 'email': return { addresses: lines(d.addresses) }
    case 'telegram': return { chatId: d.chatId.trim() }
    case 'webhook': return { url: d.url.trim() }
    case 'slack':
    case 'discord': return {}
    case 'sms': return {
      provider: d.provider === 'twilio'
        ? { name: 'twilio', accountSid: d.accountSid.trim(), from: d.from.trim() }
        : { name: 'http', url: d.gatewayUrl.trim() },
      to: lines(d.numbers),
    }
  }
}

/** The secret field each channel type keeps write-only; a webhook's key is made by the server. */
function secretField(d: Draft): string | null {
  if (d.type === 'telegram') return 'botToken'
  if (d.type === 'sms') return d.provider === 'twilio' ? 'authToken' : 'token'
  if (d.type === 'slack' || d.type === 'discord') return 'webhookUrl'
  return null
}

/** What a saved secret belongs to, as the server compares it: an edit that changes it drops the saved secret. */
function secretBinding(d: Draft): string {
  const host = (raw: string) => {
    try {
      return new URL(raw.trim()).host
    } catch {
      return raw.trim().toLowerCase()
    }
  }
  if (d.type === 'webhook') return host(d.url)
  if (d.type !== 'sms') return ''
  return d.provider === 'twilio' ? `twilio|${d.accountSid.trim()}` : `http|${host(d.gatewayUrl)}`
}

export function ChannelForm({ base, scope, channel, open, onOpenChange, onSaved }: {
  readonly base: string
  readonly scope: AlertingScope
  readonly channel: AlertChannel | null
  readonly open: boolean
  readonly onOpenChange: (open: boolean) => void
  readonly onSaved: (name: string, signingKey: string | null) => void
}) {
  const { t } = useI18n()
  const { pushToast } = useToast()
  const [d, setD] = useState<Draft>(() => draftOf(channel))
  const [saving, setSaving] = useState(false)
  const [error, setError] = useState<string | null>(null)

  useEffect(() => {
    if (open) {
      setD(draftOf(channel))
      setError(null)
    }
  }, [channel, open])

  const set = <K extends keyof Draft>(key: K, value: Draft[K]) => setD(prev => ({ ...prev, [key]: value }))
  const field = secretField(d)
  const rebound = channel !== null && secretBinding(draftOf(channel)) !== secretBinding(d)
  const saved = channel?.secret?.set ?? false
  const secretSet = saved && !rebound
  const dropsSecret = saved && rebound
  const needsSecret = field !== null && !secretSet && d.secret.trim() === ''

  const save = async () => {
    setSaving(true)
    setError(null)
    const body: Record<string, unknown> = {
      type: d.type,
      name: d.name.trim(),
      enabled: d.enabled,
      minSeverity: d.minSeverity,
      categories: d.categories,
      settings: settingsOf(d),
      escalation: d.escalation,
    }
    if (scope !== 'account') body.accounts = d.accounts
    if (field) {
      if (d.secret.trim() !== '') body.secret = { [field]: d.secret.trim() }
      else if (d.clearSecret) body.secret = null
    }
    try {
      const res = channel
        ? await apiPut<{ channel: AlertChannel; signingKey: string | null }>(`${base}/channels/${encodeURIComponent(channel.id)}`, body)
        : await apiPost<{ channel: AlertChannel; signingKey: string | null }>(`${base}/channels`, body)
      pushToast({ tone: 'ok', title: t('alerting.form.saved', { name: res.channel.name }) })
      onSaved(res.channel.name, res.signingKey)
    } catch (err) {
      const message = err instanceof ApiError ? err.message : t('states.errorDefaultBody')
      setError(message)
      if (err instanceof ApiError && err.unknownOutcome) {
        pushToast({ tone: 'warn', title: t('alerting.form.saveUnknown'), description: message })
      }
    } finally {
      setSaving(false)
    }
  }

  const typeOptions = CHANNEL_TYPES.map(v => ({ value: v, label: t(`alerting.channelType.${v}`) }))
  const severityOptions = SEVERITIES.map(v => ({ value: v, label: t(`alerting.severity.${v}`) }))
  const providerOptions = [
    { value: 'twilio', label: t('alerting.form.providerTwilio') },
    { value: 'http', label: t('alerting.form.providerHttp') },
  ]
  const textarea = 'ds-input min-h-24 w-full py-2'

  return (
    <Drawer
      open={open}
      onOpenChange={onOpenChange}
      busy={saving}
      title={channel ? t('alerting.form.titleEdit', { name: channel.name }) : t('alerting.form.titleNew')}
      description={t(`alerting.form.help.${d.type}`)}
      footer={
        <>
          <Button variant="secondary" disabled={saving} onClick={() => onOpenChange(false)}>{t('common.cancel')}</Button>
          <Button variant="primary" loading={saving}
            disabled={d.name.trim() === '' || d.categories.length === 0 || needsSecret}
            onClick={() => void save()}>
            {t('alerting.form.save')}
          </Button>
        </>
      }
    >
      <Form className="ds-form flex flex-col gap-6" onSubmit={e => { e.preventDefault(); void save() }}>
        {error ? <p className="text-sm text-bad" role="alert">{error}</p> : null}
        <div className="grid grid-cols-1 gap-4 sm:grid-cols-2">
          <Field label={t('alerting.form.type')} hint={channel ? t('alerting.form.typeFixed') : undefined}>
            {({ id, describedBy }) => (
              <Select id={id} ariaDescribedBy={describedBy} value={d.type} options={typeOptions} disabled={channel !== null}
                onValueChange={v => set('type', v as ChannelType)} />
            )}
          </Field>
          <Field label={t('alerting.form.name')} required>
            {({ id, describedBy }) => <Input id={id} aria-describedby={describedBy} value={d.name} maxLength={64} onChange={e => set('name', e.target.value)} />}
          </Field>
        </div>

        {d.type === 'email' ? (
          <Field label={t('alerting.form.addresses')} hint={t('alerting.form.addressesHint')} required>
            {({ id, describedBy }) => (
              <textarea id={id} aria-describedby={describedBy} dir="ltr" className={textarea} value={d.addresses}
                onChange={e => set('addresses', e.target.value)} />
            )}
          </Field>
        ) : null}

        {d.type === 'telegram' ? (
          <div className="grid grid-cols-1 gap-4 sm:grid-cols-2">
            <Field label={t('alerting.form.chatId')} hint={t('alerting.form.chatIdHint')} required>
              {({ id, describedBy }) => <Input id={id} aria-describedby={describedBy} technicalLtr value={d.chatId} onChange={e => set('chatId', e.target.value)} />}
            </Field>
            <SecretInput label={t('alerting.secretField.botToken')} value={d.secret} saved={secretSet} rebound={dropsSecret}
              onChange={v => set('secret', v)} />
          </div>
        ) : null}

        {d.type === 'sms' ? (
          <>
            <Field label={t('alerting.form.provider')}>
              {({ id, describedBy }) => <Select id={id} ariaDescribedBy={describedBy} value={d.provider} options={providerOptions}
                onValueChange={v => set('provider', v as Draft['provider'])} />}
            </Field>
            {d.provider === 'twilio' ? (
              <div className="grid grid-cols-1 gap-4 sm:grid-cols-2">
                <Field label={t('alerting.form.accountSid')} required>
                  {({ id, describedBy }) => <Input id={id} aria-describedby={describedBy} technicalLtr value={d.accountSid} onChange={e => set('accountSid', e.target.value)} />}
                </Field>
                <Field label={t('alerting.form.from')} hint={t('alerting.form.fromHint')} required>
                  {({ id, describedBy }) => <Input id={id} aria-describedby={describedBy} technicalLtr value={d.from} onChange={e => set('from', e.target.value)} />}
                </Field>
                <SecretInput label={t('alerting.secretField.authToken')} value={d.secret} saved={secretSet} rebound={dropsSecret}
                  onChange={v => set('secret', v)} />
              </div>
            ) : (
              <div className="grid grid-cols-1 gap-4 sm:grid-cols-2">
                <Field label={t('alerting.form.gatewayUrl')} hint={t('alerting.form.gatewayHint')} required>
                  {({ id, describedBy }) => <Input id={id} aria-describedby={describedBy} technicalLtr type="url" value={d.gatewayUrl} onChange={e => set('gatewayUrl', e.target.value)} />}
                </Field>
                <SecretInput label={t('alerting.secretField.token')} value={d.secret} saved={secretSet} rebound={dropsSecret}
                  onChange={v => set('secret', v)} />
              </div>
            )}
            <Field label={t('alerting.form.numbers')} hint={t('alerting.form.numbersHint')} required>
              {({ id, describedBy }) => (
                <textarea id={id} aria-describedby={describedBy} dir="ltr" className={textarea} value={d.numbers}
                  onChange={e => set('numbers', e.target.value)} />
              )}
            </Field>
          </>
        ) : null}

        {d.type === 'webhook' ? (
          <Field label={t('alerting.form.webhookUrl')} hint={t(rebound ? 'alerting.form.keyRebound' : 'alerting.form.webhookHint')} required>
            {({ id, describedBy }) => <Input id={id} aria-describedby={describedBy} technicalLtr type="url" value={d.url} onChange={e => set('url', e.target.value)} />}
          </Field>
        ) : null}

        {d.type === 'slack' || d.type === 'discord' ? (
          <SecretInput label={t('alerting.secretField.webhookUrl')} value={d.secret} saved={secretSet} rebound={false}
            onChange={v => set('secret', v)} />
        ) : null}

        {field && secretSet ? (
          <Switch checked={d.clearSecret} disabled={d.secret.trim() !== ''} onCheckedChange={v => set('clearSecret', v)}
            label={t('alerting.form.clearSecret')} description={t('alerting.form.clearSecretHint')} />
        ) : null}

        <fieldset className="flex flex-col gap-4">
          <legend className="mb-2 font-medium text-text">{t('alerting.form.receives')}</legend>
          <Field label={t('alerting.form.minSeverity')}>
            {({ id, describedBy }) => <Select id={id} ariaDescribedBy={describedBy} value={d.minSeverity} options={severityOptions}
              onValueChange={v => set('minSeverity', v as AlertSeverity)} />}
          </Field>
          {CATEGORIES.map(cat => (
            <Switch key={cat} checked={d.categories.includes(cat)}
              label={t(`alerting.category.${cat}`)} description={t(`alerting.form.categoryHelp.${cat}`)}
              onCheckedChange={on => set('categories', on ? [...d.categories, cat] : d.categories.filter(c => c !== cat))} />
          ))}
          {scope !== 'account' ? (
            <Switch checked={d.accounts} onCheckedChange={v => set('accounts', v)}
              label={t('alerting.form.accounts')} description={t(`alerting.form.accountsHelp.${scope}`)} />
          ) : null}
          <Switch checked={d.escalation} onCheckedChange={v => set('escalation', v)}
            label={t('alerting.form.escalation')} description={t('alerting.form.escalationHelp')} />
          <Switch checked={d.enabled} onCheckedChange={v => set('enabled', v)} label={t('alerting.form.enabled')} />
        </fieldset>
      </Form>
    </Drawer>
  )
}

/** A write-only secret; `rebound` says the receiver changed, so the saved one is not kept. */
function SecretInput({ label, value, saved, rebound, onChange }: {
  readonly label: string
  readonly value: string
  readonly saved: boolean
  readonly rebound: boolean
  readonly onChange: (value: string) => void
}) {
  const { t } = useI18n()
  const hint = rebound ? 'alerting.form.secretRebound' : saved ? 'alerting.form.secretKeep' : 'alerting.form.secretWriteOnly'
  return (
    <Field label={label} required={!saved} hint={t(hint)}>
      {({ id, describedBy }) => (
        <Input id={id} aria-describedby={describedBy} type="password" autoComplete="off" technicalLtr
          allowPasswordToggle value={value} onChange={e => onChange(e.target.value)} />
      )}
    </Field>
  )
}
