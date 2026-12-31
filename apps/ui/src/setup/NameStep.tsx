import { Globe, RefreshCw, ShieldCheck } from 'lucide-react'
import { useEffect, useState } from 'react'
import { Bdi } from '../components/Bdi.tsx'
import { Button } from '../components/Button.tsx'
import { Field } from '../components/Field.tsx'
import { FormScope, useForm } from '../components/Form.tsx'
import { Input } from '../components/Input.tsx'
import { StatusBadge, type StatusTone } from '../components/StatusBadge.tsx'
import { Switch } from '../components/Switch.tsx'
import { loadNamespace, useI18n } from '../lib/i18n.tsx'
import { setupApi, type Choices, type NameCheck, type NameState, type Survey } from './api.ts'
import { StepCard } from './StepCard.tsx'
import { TermsCheck } from './TermsCheck.tsx'

await loadNamespace('setup')

const TONES: Record<NameState, StatusTone> = { here: 'ok', elsewhere: 'warn', missing: 'neutral' }
/** The rule scripts/install.sh holds: lowercase labels, two or more, the last one a word; or an IPv4 address. */
const NAME = /^(?=.{1,248}$)([a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z]([a-z0-9-]{0,61}[a-z0-9])?$/
const ADDRESS = /^((25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)(\.(?!$)|$)){4}$/

export function NameStep({ survey, choices, onChange, onBack, onNext }: {
  readonly survey: Survey
  readonly choices: Choices
  readonly onChange: (next: Choices) => void
  readonly onBack: () => void
  readonly onNext: () => void
}) {
  const { t } = useI18n()
  const form = useForm()
  const [names, setNames] = useState<readonly NameCheck[] | null>(null)
  const [asking, setAsking] = useState(false)
  const [round, setRound] = useState(0)
  const [stopped, setStopped] = useState(false)
  // A server without a domain has the panel on its own address, which needs no record and has no names before it.
  const address = ADDRESS.test(choices.hostname)
  const valid = address ? survey.addresses.includes(choices.hostname) : NAME.test(choices.hostname)
  // The two names before it only spare the port in the address, so nothing waits for them.
  const pointed = address || names?.find(item => item.name === choices.hostname)?.state === 'here'

  // The names are looked up from the server itself, as the certificate's issuer will find them, and again and again.
  useEffect(() => {
    if (!valid || address) { setNames(null); return }
    const stop = new AbortController()
    const ask = () => {
      setAsking(true)
      setupApi.names(choices.hostname, stop.signal)
        .then(answer => setNames(answer.names), () => undefined)
        .finally(() => { if (!stop.signal.aborted) setAsking(false) })
    }
    const first = window.setTimeout(ask, 400)
    const again = window.setInterval(ask, 15_000)
    return () => { stop.abort(); window.clearTimeout(first); window.clearInterval(again) }
  }, [choices.hostname, valid, address, round])

  const go = () => {
    if (!form.check()) return
    if (choices.certificate && !pointed) { setStopped(true); return }
    if (choices.certificate && !choices.acceptTerms) { document.getElementById('setup-terms')?.focus(); setStopped(true); return }
    onNext()
  }
  const suggested = choices.hostname === survey.suggested.hostname && survey.hostnameSource !== 'none'

  return (
    <StepCard icon={Globe} title={t('setup.name.title')} text={t('setup.name.text')} onBack={onBack} onNext={go}>
      <FormScope form={form}>
        <div className="space-y-6">
          <Field
            label={t('setup.name.hostname')}
            required
            hint={t(suggested ? `setup.name.from.${survey.hostnameSource}` : 'setup.name.hint')}
            problem={choices.hostname && !valid ? t(address ? 'setup.name.otherAddress' : 'setup.name.invalid') : null}
          >
            {({ id, describedBy, invalid }) => (
              <Input id={id} aria-describedby={describedBy} aria-invalid={invalid} technicalLtr autoComplete="off" value={choices.hostname} placeholder="panel.example.com"
                onChange={event => { onChange({ ...choices, hostname: event.target.value.trim().toLowerCase() }); setStopped(false) }} />
            )}
          </Field>

          {valid && !address && (
            <section aria-labelledby="setup-names" className="rounded-control border border-line">
              <header className="flex flex-wrap items-center gap-3 border-b border-line bg-subtle px-4 py-2">
                <h3 id="setup-names" className="text-[14px] leading-(--ds-lh-14) font-semibold">{t('setup.name.records')}</h3>
                <Button className="ms-auto" size="sm" variant="ghost" loading={asking} onClick={() => setRound(now => now + 1)} leadingIcon={<RefreshCw className="size-4" />}>{t('setup.name.check')}</Button>
              </header>
              <ul className="list-none divide-y divide-line p-0" aria-live="polite">
                {['', 'whm.', 'mail.'].map(prefix => {
                  const name = prefix + choices.hostname
                  const found = names?.find(item => item.name === name)
                  const optional = prefix !== '' && found?.state === 'missing'
                  return (
                    <li key={prefix} className="grid gap-x-4 gap-y-1 px-4 py-3 sm:grid-cols-[minmax(0,1fr)_auto] sm:items-center">
                      <div className="min-w-0">
                        <Bdi className="block font-mono text-[14px] leading-(--ds-lh-14) font-medium wrap-anywhere">{name}</Bdi>
                        <span className="text-[13px] leading-(--ds-lh-13) text-muted">
                          {t(`setup.name.opens.${prefix === '' ? 'xpanel' : prefix === 'whm.' ? 'xwhm' : 'xmail'}`)}
                          {found && found.state !== 'here' && !optional && survey.addresses[0] && <> · {t('setup.name.record')} <Bdi className="font-mono">A {survey.addresses[0]}</Bdi></>}
                        </span>
                      </div>
                      <StatusBadge className="justify-self-start" tone={found ? TONES[found.state] : 'neutral'} label={found ? t(`setup.name.states.${optional ? 'optional' : found.state}`, { address: found.addresses[0] ?? '' }) : t('setup.name.states.asking')} />
                    </li>
                  )
                })}
              </ul>
            </section>
          )}

          <section className="rounded-control border border-line p-4">
            <Switch checked={choices.certificate} onCheckedChange={certificate => { onChange({ ...choices, certificate }); setStopped(false) }} label={t('setup.name.certificate')} description={t(address ? 'setup.name.certificateAddress' : 'setup.name.certificateText')} />
            {choices.certificate && (
              <div className="mt-4 border-t border-line pt-4">
                <TermsCheck choices={choices} describedBy={stopped && !choices.acceptTerms ? 'setup-stopped' : undefined} onChange={changed => { onChange(changed); setStopped(false) }} />
              </div>
            )}
          </section>

          {stopped && (
            <div id="setup-stopped" role="alert" className="flex flex-wrap items-center gap-x-4 gap-y-3 rounded-control border border-warn-line bg-warn-soft p-4">
              <p className="min-w-0 grow basis-64 text-[14px] leading-(--ds-lh-14) text-warn">{t(pointed ? 'setup.name.termsMissing' : 'setup.name.notPointed')}</p>
              {!pointed && <Button leadingIcon={<ShieldCheck className="size-4" />} onClick={() => { onChange({ ...choices, certificate: false }); setStopped(false) }}>{t('setup.name.later')}</Button>}
            </div>
          )}
        </div>
      </FormScope>
    </StepCard>
  )
}
