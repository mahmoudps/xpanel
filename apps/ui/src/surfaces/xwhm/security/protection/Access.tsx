import { UserPlus, X } from 'lucide-react'
import { useMemo, useState } from 'react'
import {
  Bdi, Button, Card, CardBody, CardFooter, CardHeader, Combobox, Field, LiveFormNotice, Segmented, Switch,
} from '../../../../components/index.ts'
import { apiDelete, apiPut } from '../../../../lib/api-client.ts'
import { isNetwork } from '../../../../lib/form-rules.ts'
import { useLiveForm } from '../../../../lib/live-resource.ts'
import { useSecurityText } from '../i18n.ts'
import '../messages.ts'
import { ListTextareaField } from '../shared.tsx'
import { linesOf, type Change, type Countries, type Firewall } from './firewall.ts'
import { countryCodes, useNames } from './names.ts'

interface CardProps {
  readonly fw: Firewall
  readonly locked: boolean
  readonly change: Change
}

/** Which countries stay out, and of what. */
export function CountriesCard({ fw, locked, change }: CardProps) {
  const { t, locale } = useSecurityText()
  const names = useNames()
  const saved = useMemo(() => ({
    mode: fw.countries?.mode ?? 'block', scope: fw.countries?.scope ?? 'sign-in', codes: fw.countries?.codes ?? [], revision: fw.revision,
  }), [fw])
  const form = useLiveForm(saved, saved)
  const { mode, scope, codes, revision } = form.values
  const [busy, setBusy] = useState(false)
  const missing = fw.observation?.countryDatabase === false
  const options = useMemo(() => countryCodes()
    .map(code => ({ value: code, label: names.country(code), description: code }))
    .toSorted((a, b) => a.label.localeCompare(b.label, locale)), [names, locale])
  const save = async (send: () => Promise<unknown>) => {
    setBusy(true)
    await change(send)
    setBusy(false)
  }
  return (
    <Card>
      <CardHeader title={t('xwhmSecurity.protection.countries')} subtitle={t('xwhmSecurity.protection.countriesHint')} />
      <CardBody>
        <div className="ds-form">
          <LiveFormNotice form={form} />
          {missing && <p className="text-[14px] leading-(--ds-lh-14) text-warn" role="status">{t('xwhmSecurity.protection.noCountryDatabase')}</p>}
          <div className="ds-field">
            <span className="text-[14px] leading-(--ds-lh-14) font-medium text-text" aria-hidden="true">{t('xwhmSecurity.protection.countryMode')}</span>
            <Segmented label={t('xwhmSecurity.protection.countryMode')} value={mode} onChange={next => form.set('mode', next)} options={[
              { value: 'block', label: t('xwhmSecurity.protection.refuseThese') },
              { value: 'allow', label: t('xwhmSecurity.protection.onlyThese') },
            ]} />
          </div>
          <div className="ds-field">
            <span className="text-[14px] leading-(--ds-lh-14) font-medium text-text" aria-hidden="true">{t('xwhmSecurity.protection.countryScope')}</span>
            <Segmented label={t('xwhmSecurity.protection.countryScope')} value={scope} onChange={next => form.set('scope', next as Countries['scope'])} options={[
              { value: 'sign-in', label: t('xwhmSecurity.protection.scopeSignIn') },
              { value: 'sites', label: t('xwhmSecurity.protection.scopeSites') },
            ]} />
          </div>
          <Field label={t('xwhmSecurity.protection.addCountry')}>
            {({ id }) => (
              <Combobox id={id} value="" options={options.filter(option => !codes.includes(option.value))} disabled={missing}
                placeholder={t('xwhmSecurity.protection.chooseCountry')} searchPlaceholder={t('common.search')}
                onChange={code => { if (code) form.set('codes', [...codes, code]) }} />
            )}
          </Field>
          {codes.length === 0
            ? <p className="text-[14px] leading-(--ds-lh-14) text-text-2">{t('xwhmSecurity.protection.noCountry')}</p>
            : (
              <ul className="flex flex-wrap gap-2" aria-label={t('xwhmSecurity.protection.countries')}>
                {codes.map(code => (
                  <li key={code}>
                    <button type="button" className="ds-chip ds-chip--filter" onClick={() => form.set('codes', codes.filter(other => other !== code))}
                      aria-label={t('xwhmSecurity.protection.removeName', { name: names.country(code) })}>
                      {names.country(code)}<X className="size-4" aria-hidden="true" />
                    </button>
                  </li>
                ))}
              </ul>
            )}
          {mode === 'allow' && codes.length > 0 && (
            <p className="text-[13px] leading-(--ds-lh-13) text-text-2">{t('xwhmSecurity.protection.onlyTheseHint')}</p>
          )}
        </div>
      </CardBody>
      <CardFooter>
        {fw.countries && (
          <Button variant="secondary" disabled={locked || busy}
            onClick={() => void save(async () => {
              await apiDelete('/api/firewall/countries', { expectedRevision: fw.revision })
              form.discard()
            })}>
            {t('xwhmSecurity.protection.letEveryCountryIn')}
          </Button>
        )}
        <Button variant="primary" loading={busy} disabled={locked || missing || !form.dirty || codes.length === 0}
          onClick={() => void save(async () => {
            await apiPut('/api/firewall/countries', { mode, scope, codes, expectedRevision: revision })
            form.markSaved()
          })}>
          {t('common.save')}
        </Button>
      </CardFooter>
    </Card>
  )
}

/** The addresses no limit, country rule or automatic block holds back. */
export function TrustedCard({ fw, locked, change }: CardProps) {
  const { t } = useSecurityText()
  const saved = useMemo(() => ({ text: fw.trusted.join('\n'), revision: fw.revision }), [fw])
  const form = useLiveForm(saved, saved)
  const [busy, setBusy] = useState(false)
  const addresses = linesOf(form.values.text)
  const wrong = addresses.find(address => !isNetwork(address))
  const own = fw.session.ip
  return (
    <Card>
      <CardHeader title={t('xwhmSecurity.protection.trusted')} subtitle={t('xwhmSecurity.protection.trustedHint')} />
      <CardBody>
        <div className="ds-form">
          <LiveFormNotice form={form} />
          <ListTextareaField label={t('xwhmSecurity.protection.addressesOnePerLine')} value={form.values.text} rows={5}
            onChange={text => form.set('text', text)} placeholder={'203.0.113.7\n198.51.100.0/24'}
            error={wrong ? t('xwhmSecurity.protection.notAnAddress', { value: wrong }) : undefined} />
          {own && !addresses.includes(own) && (
            <div>
              <Button variant="secondary" size="sm" leadingIcon={<UserPlus className="size-4" aria-hidden="true" />}
                onClick={() => form.set('text', [...addresses, own].join('\n'))}>
                <span>{t('xwhmSecurity.protection.addMyAddress')} <Bdi>{own}</Bdi></span>
              </Button>
            </div>
          )}
        </div>
      </CardBody>
      <CardFooter>
        <Button variant="primary" loading={busy} disabled={locked || !form.dirty || wrong !== undefined}
          onClick={() => {
            setBusy(true)
            void change(async () => {
              await apiPut('/api/firewall/trusted', { addresses, expectedRevision: form.values.revision })
              form.markSaved()
            }).then(() => setBusy(false))
          }}>
          {t('common.save')}
        </Button>
      </CardFooter>
    </Card>
  )
}

/** The switch of the whole firewall and of the answer to a ping. */
export function EngineCard({ fw, locked, change }: CardProps) {
  const { t } = useSecurityText()
  const saved = useMemo(() => ({ enabled: fw.enabled, blockPing: fw.blockPing, revision: fw.revision }), [fw])
  const form = useLiveForm(saved, saved)
  const { enabled, blockPing, revision } = form.values
  const [busy, setBusy] = useState(false)
  return (
    <Card>
      <CardHeader title={t('xwhmSecurity.protection.engine')} />
      <CardBody>
        <div className="ds-form">
          <LiveFormNotice form={form} />
          <Switch checked={enabled} onCheckedChange={on => form.set('enabled', on)} label={t('xwhmSecurity.firewall.enableHostFirewallNftables')}
            description={t('xwhmSecurity.firewall.selflockoutGuardPreservesCurrentPanel')} />
          <Switch checked={blockPing} onCheckedChange={on => form.set('blockPing', on)} label={t('xwhmSecurity.firewall.dropInboundIcmpEchoPing')} />
        </div>
      </CardBody>
      <CardFooter>
        <Button variant="primary" loading={busy} disabled={locked || !form.dirty}
          onClick={() => {
            setBusy(true)
            void change(async () => {
              await apiPut('/api/firewall/policy', { enabled, blockPing, expectedRevision: revision })
              form.markSaved()
            }).then(() => setBusy(false))
          }}>
          {t('common.save')}
        </Button>
      </CardFooter>
    </Card>
  )
}
