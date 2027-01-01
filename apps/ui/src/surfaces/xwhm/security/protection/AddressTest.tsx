import { Check, Minus, X } from 'lucide-react'
import { useState } from 'react'
import { Bdi, Button, Card, CardBody, CardHeader, Field, Form, Input, StatusBadge } from '../../../../components/index.ts'
import { apiPost, apiPut } from '../../../../lib/api-client.ts'
import { isNetwork, isWholeNumber } from '../../../../lib/form-rules.ts'
import { describeApiError, useSecurityText } from '../i18n.ts'
import '../messages.ts'
import type { Change, Firewall } from './firewall.ts'
import { useNames } from './names.ts'

interface Step {
  readonly gate: 'blocked' | 'flood' | 'country' | 'closed'
  readonly passed: boolean
  readonly reason: string
  readonly rule?: string
  readonly door?: string
}

export interface TestAnswer {
  readonly port: number
  readonly country: string | null
  readonly door: string | null
  readonly passed: boolean
  readonly steps: readonly Step[]
}

/** Asks the server what a new connection meets, gate by gate, and offers the one change that lets it in. */
export function AddressTest({ fw, locked, change, onRules }: {
  readonly fw: Firewall
  readonly locked: boolean
  readonly change: Change
  readonly onRules: () => void
}) {
  const { t, locale } = useSecurityText()
  const names = useNames()
  const [address, setAddress] = useState(fw.session.ip ?? '')
  const [port, setPort] = useState('22')
  const [asked, setAsked] = useState<{ readonly address: string; readonly answer: TestAnswer } | null>(null)
  const [failed, setFailed] = useState<string | null>(null)
  const [busy, setBusy] = useState(false)

  const ask = async (from: string) => {
    setBusy(true)
    setFailed(null)
    try {
      setAsked({ address: from, answer: await apiPost<TestAnswer>('/api/firewall/test', { address: from, port: Number(port), udp: false }) })
    } catch (err) {
      setAsked(null)
      setFailed(describeApiError(err, locale).message)
    } finally {
      setBusy(false)
    }
  }

  const answer = asked?.answer
  const last = answer?.steps.at(-1)
  const service = answer?.door ? names.door(answer.door) : t('xwhmSecurity.protection.portNumber', { port: String(answer?.port ?? '') })
  const text = ({ gate, reason, passed, rule }: Step): string => {
    const country = names.country(answer?.country ?? '')
    if (reason === 'rule') {
      const note = fw.rules.find(one => one.id === rule)?.comment || rule || ''
      return passed ? t('xwhmSecurity.protection.stepRuleOpens', { rule: note }) : t('xwhmSecurity.protection.stepRuleRefuses', { rule: note })
    }
    const said: Readonly<Record<string, string>> = {
      'blocked none': t('xwhmSecurity.protection.stepNotBlocked'),
      'blocked trusted': t('xwhmSecurity.protection.stepTrusted'),
      'blocked sign_in_ban': t('xwhmSecurity.protection.stepSignInBan'),
      'blocked flood_block': t('xwhmSecurity.protection.stepFloodBlock'),
      'blocked hand_block': t('xwhmSecurity.protection.stepHandBlock'),
      'known bad_address': t('xwhmSecurity.protection.stepKnown'),
      'flood within': t('xwhmSecurity.protection.stepWithinLimits'),
      'flood trusted': t('xwhmSecurity.protection.stepNoLimits'),
      'country none': t('xwhmSecurity.protection.stepCountryAllowed'),
      'country country': t('xwhmSecurity.protection.stepCountryRefused', { country }),
      'closed firewall_off': t('xwhmSecurity.protection.stepFirewallOff'),
      'closed no_rule': t('xwhmSecurity.protection.stepNoRule', { port: String(answer?.port ?? '') }),
      'closed database': t('xwhmSecurity.protection.stepDatabaseClosed'),
      'closed shared_folders': t('xwhmSecurity.protection.stepServerOpens', { port: String(answer?.port ?? '') }),
      'closed program': t('xwhmSecurity.protection.stepServerOpens', { port: String(answer?.port ?? '') }),
      'closed door': passed ? t('xwhmSecurity.protection.stepDoorOpen', { service })
        : fw.doors[answer?.door ?? '']?.mode === 'chosen' ? t('xwhmSecurity.protection.stepDoorChosen', { service })
        : t('xwhmSecurity.protection.stepDoorClosed', { service }),
    }
    if (passed && reason === 'database') return t('xwhmSecurity.protection.stepServerOpens', { port: String(answer?.port ?? '') })
    return said[`${gate} ${reason}`] ?? reason
  }

  /** The smallest change that lets this one address in. */
  const letIn = async () => {
    if (!asked || !answer || !last) return
    const from = asked.address
    const revision = { expectedRevision: fw.revision }
    const door = answer.door ? fw.doors[answer.door] : undefined
    const send = ['sign_in_ban', 'flood_block', 'hand_block'].includes(last.reason)
      ? () => apiPost('/api/firewall/bans/unban', { addresses: [from] })
      : last.reason === 'country'
      ? () => apiPut('/api/firewall/trusted', { addresses: [...fw.trusted, from], ...revision })
      : last.reason === 'door' && answer.door
      ? () => apiPut(`/api/firewall/doors/${answer.door}`, { mode: 'chosen', sources: [...door?.sources ?? [], from], ...revision })
      : () => apiPost('/api/firewall/rules', {
          kind: 'port', action: 'allow', protocol: 'tcp', port: String(answer.port), source: from, forwardTo: null, list: null,
          comment: '', enabled: true, position: 0, ...revision,
        })
    setBusy(true)
    if (await change(send)) await ask(from)
    setBusy(false)
  }

  return (
    <Card>
      <CardHeader className="border-b-0 pb-0" title={t('xwhmSecurity.protection.testAddress')}
        actions={answer && (answer.passed
          ? <StatusBadge tone="ok" label={t('xwhmSecurity.protection.passed')} />
          : <StatusBadge tone="bad" label={t('xwhmSecurity.protection.stopped')} />)} />
      <CardBody>
        <Form onSubmit={event => { event.preventDefault(); void ask(address.trim()) }}>
          <div className="grid items-start gap-3 grid-cols-[minmax(0,1fr)_auto] @min-[24rem]/page:grid-cols-[minmax(0,1fr)_5.5rem_auto]">
            <Field className="col-span-2 @min-[24rem]/page:col-span-1" label={t('xwhmSecurity.protection.address')} required problem={isNetwork(address.trim()) && !address.includes('/') ? null : t('xwhmSecurity.protection.oneAddress')}>
              {({ id }) => <Input id={id} value={address} onChange={event => setAddress(event.target.value)} technicalLtr autoComplete="off" />}
            </Field>
            <Field label={t('xwhmSecurity.protection.port')} required problem={isWholeNumber(port.trim(), 1, 65535) ? null : t('xwhmSecurity.protection.onePort')}>
              {({ id }) => <Input id={id} value={port} onChange={event => setPort(event.target.value)} technicalLtr inputMode="numeric" autoComplete="off" />}
            </Field>
            <Button type="submit" variant="secondary" loading={busy} className="mt-[30px]">{t('xwhmSecurity.protection.test')}</Button>
          </div>
        </Form>
        <div aria-live="polite">
          {failed && <p className="mt-4 text-[14px] text-bad">{failed}</p>}
          {asked && answer && last && (
            <div className="mt-4 grid justify-items-start gap-4">
              <p className="text-[13px] leading-(--ds-lh-13) text-text-2">
                <Bdi className="font-mono">{asked.address}</Bdi>{answer.country && ` · ${names.country(answer.country)}`}
              </p>
              <ol className="ds-steps">
                {answer.steps.map(step => (
                  <li key={step.gate} data-state={step.passed ? undefined : 'no'}>
                    <i aria-hidden="true">{step.passed ? <Check className="size-4" /> : <X className="size-4" />}</i>
                    <span>{text(step)}</span>
                  </li>
                ))}
                <li data-state={answer.passed ? undefined : 'skipped'}>
                  <i aria-hidden="true">{answer.passed ? <Check className="size-4" /> : <Minus className="size-4" />}</i>
                  <span>{answer.passed
                    ? t('xwhmSecurity.protection.reaches', { service })
                    : t('xwhmSecurity.protection.didNotReach', { service })}</span>
                </li>
              </ol>
              {!answer.passed && (last.reason === 'rule'
                ? <Button variant="secondary" size="sm" onClick={onRules}>{t('xwhmSecurity.protection.showRules')}</Button>
                : last.reason !== 'database' && (
                  <Button variant="primary" size="sm" loading={busy} disabled={locked} onClick={() => void letIn()}>
                    {t('xwhmSecurity.protection.letIn')}
                  </Button>
                ))}
            </div>
          )}
        </div>
      </CardBody>
    </Card>
  )
}
