import { useState } from 'react'
import { Bdi, Button, Drawer, Field, Form, Input, OptionCards, StatusBadge, type StatusTone } from '../../../components/index.ts'
import { apiPost, apiPut } from '../../../lib/api-client.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { parseApiError } from './shared.tsx'
import './messages.ts'
import type { DnsRecordItem, DnsRecordType } from './types.ts'

type Provider = 'google' | 'microsoft'

interface Change {
  readonly change: 'add' | 'replace' | 'remove' | 'keep'
  readonly name: string
  readonly type: DnsRecordType
  readonly before: readonly string[]
  readonly after: string | null
}

interface Plan {
  readonly domain: string
  readonly revision: string
  readonly changes: readonly Change[]
  /** How this server delivers the domain's mail now, when it holds the domain. */
  readonly routing: { readonly before: string; readonly after: string } | null
  readonly records?: readonly DnsRecordItem[]
}

const TONE: Record<Change['change'], StatusTone> = { add: 'ok', replace: 'warn', remove: 'bad', keep: 'neutral' }
const EMPTY = { domain: '', server: '', verification: '', dkim: '', target1: '', target2: '' }

/** Points a zone's mail at Google Workspace or Microsoft 365: shows every record it would change, then saves. */
export function MailProviderDrawer({ zone, revision, onClose, onSaved }: {
  readonly zone: string
  readonly revision: string
  readonly onClose: () => void
  readonly onSaved: (plan: Plan) => void
}) {
  const { t } = useI18n()
  const say = (key: string) => t(`xpanelDomains.mailProvider.${key}`)
  const [provider, setProvider] = useState<Provider>('google')
  const [values, setValues] = useState(EMPTY)
  const [plan, setPlan] = useState<Plan | null>(null)
  const [busy, setBusy] = useState(false)
  const [problem, setProblem] = useState<string | null>(null)

  const path = `/api/dns/zones/${encodeURIComponent(zone)}/mail-provider`
  const body = {
    provider,
    domain: values.domain.trim() || null,
    server: values.server.trim() || null,
    verification: values.verification.trim() || null,
    ...(provider === 'google'
      ? { dkim: values.dkim.trim() || null }
      : { dkimTargets: [values.target1.trim(), values.target2.trim()].filter(Boolean) }),
  }
  const attempt = async (work: () => Promise<void>) => {
    setBusy(true)
    setProblem(null)
    try {
      await work()
    } catch (err) {
      setProblem(parseApiError(err, t('states.errorDefaultBody')).message)
    } finally {
      setBusy(false)
    }
  }
  const compare = () => attempt(async () => setPlan(await apiPost<Plan>(path, body)))
  const save = () => attempt(async () => {
    const saved = await apiPut<Plan>(path, { ...body, expectedZoneRevision: plan?.revision ?? revision })
    onSaved(saved)
  })
  const text = (key: keyof typeof EMPTY, placeholder: string, hint?: string) => (
    <Field label={say(key)} name={key} hint={hint}>
      {({ id, describedBy }) => (
        <Input id={id} aria-describedby={describedBy} technicalLtr placeholder={placeholder} value={values[key]} disabled={busy}
          onChange={event => setValues(now => ({ ...now, [key]: event.target.value }))} />
      )}
    </Field>
  )
  const nothing = plan?.changes.every(change => change.change === 'keep') && (!plan.routing || plan.routing.before === plan.routing.after)
  return (
    <Drawer
      open
      onOpenChange={next => { if (!next && !busy) onClose() }}
      title={say('title')}
      description={<Bdi className="font-mono wrap-anywhere">{plan?.domain ?? zone}</Bdi>}
      footer={plan ? (
        <>
          <Button disabled={busy} onClick={() => setPlan(null)}>{t('common.back')}</Button>
          <Button variant="primary" loading={busy} disabled={nothing} onClick={() => void save()}>{say('save')}</Button>
        </>
      ) : (
        <>
          <Button disabled={busy} onClick={onClose}>{t('common.cancel')}</Button>
          <Button variant="primary" type="submit" form="mail-provider" loading={busy}>{say('compare')}</Button>
        </>
      )}
    >
      <div className="space-y-6">
        {problem && <p role="alert" className="text-bad wrap-anywhere">{problem}</p>}
        {plan ? (
          <>
            <p className="text-[14px] leading-(--ds-lh-14) text-text-2">{say(nothing ? 'nothing' : 'compareNote')}</p>
            <ul className="divide-y divide-line">
              {plan.changes.map(row => (
                <li key={`${row.name} ${row.type} ${row.after ?? ''}`} className="space-y-2 py-4">
                  <div className="flex flex-wrap items-center gap-2">
                    <Bdi className="font-mono font-medium wrap-anywhere">{row.name}</Bdi>
                    <StatusBadge tone="info" label={row.type} />
                    <StatusBadge tone={TONE[row.change]} label={say(`change.${row.change}`)} />
                  </div>
                  {row.change !== 'keep' && row.before.map(value => (
                    <del key={value} className="block font-mono text-[13px] leading-(--ds-lh-13) text-muted wrap-anywhere"><Bdi>{value}</Bdi></del>
                  ))}
                  {row.after !== null && <Bdi className="block font-mono text-[13px] leading-(--ds-lh-13) wrap-anywhere">{row.after}</Bdi>}
                </li>
              ))}
            </ul>
            {plan.routing && plan.routing.before !== plan.routing.after && <p>{say('routing')}</p>}
            {!nothing && <p className="text-[13px] leading-(--ds-lh-13) text-text-2">{say('oldMail')}</p>}
          </>
        ) : (
          <Form id="mail-provider" className="ds-form" onSubmit={() => void compare()}>
            <OptionCards<Provider>
              legend={say('provider')}
              value={provider}
              onChange={setProvider}
              options={[{ value: 'google', title: 'Google Workspace' }, { value: 'microsoft', title: 'Microsoft 365' }]}
            />
            <p className="text-[14px] leading-(--ds-lh-14) text-text-2">{say('note')}</p>
            {text('verification', provider === 'google' ? 'google-site-verification=…' : 'MS=ms12345678')}
            {provider === 'google' ? text('dkim', 'v=DKIM1; k=rsa; p=…', say('dkimNote')) : (
              <>
                {text('target1', 'selector1-example-com._domainkey.example.onmicrosoft.com')}
                {text('target2', 'selector2-example-com._domainkey.example.onmicrosoft.com')}
              </>
            )}
            {text('server', provider === 'google' ? 'smtp.google.com' : `${zone.replaceAll('.', '-')}.mail.protection.outlook.com`, say('serverNote'))}
            {text('domain', zone, say('domainNote'))}
          </Form>
        )}
      </div>
    </Drawer>
  )
}
