import { useMemo, useState } from 'react'
import { Link } from 'react-router'
import {
  Button, Card, CardBody, CardFooter, CardHeader, LiveFormNotice, RangeField, Segmented,
} from '../../../../components/index.ts'
import { apiPut } from '../../../../lib/api-client.ts'
import { isNetwork } from '../../../../lib/form-rules.ts'
import { useLiveForm, type LiveForm } from '../../../../lib/live-resource.ts'
import { LargestUpload } from '../../LargestUpload.tsx'
import { useSecurityText } from '../i18n.ts'
import '../messages.ts'
import { joinLineList, ListTextareaField, parseLineList } from '../shared.tsx'
import type { Change } from './firewall.ts'
import { AS_SHIPPED, type WafView } from './waf.ts'

interface Draft {
  readonly rate: number | null
  readonly burst: number | null
  readonly answer: '403' | '444'
  readonly addresses: string
  readonly paths: string
  readonly programs: string
  readonly revision: string
}

const EMPTY: Draft = { rate: null, burst: null, answer: '403', addresses: '', paths: '', programs: '', revision: '' }

/** The lists and the limits are one saved policy, so both tabs edit one draft. */
export function useWafForm(waf: WafView | null, change: Change) {
  const { t } = useSecurityText()
  const saved = useMemo((): Draft | null => {
    if (!waf) return null
    const policy = waf.policy ?? AS_SHIPPED
    return {
      rate: policy.requestsPerSecond, burst: policy.burst, answer: String(policy.deniedResponse) as Draft['answer'],
      addresses: joinLineList(policy.denyIps), paths: joinLineList(policy.denyPaths), programs: joinLineList(policy.denyUserAgents), revision: waf.revision,
    }
  }, [waf])
  const form = useLiveForm(saved, EMPTY)
  const [busy, setBusy] = useState(false)
  const { rate, burst, answer, addresses, paths, programs, revision } = form.values
  const wrong = parseLineList(addresses).find(address => !isNetwork(address)) ?? null
  const save = async () => {
    setBusy(true)
    await change(async () => {
      await apiPut('/api/server/sec/waf', {
        expectedRevision: revision,
        policy: {
          requestsPerSecond: rate, burst: rate === null ? null : burst ?? 0, deniedResponse: Number(answer),
          denyIps: parseLineList(addresses), denyPaths: parseLineList(paths), denyUserAgents: parseLineList(programs),
          modsecurity: (waf?.policy ?? AS_SHIPPED).modsecurity,
        },
      })
      form.markSaved()
    }, t('xwhmSecurity.protection.saved'))
    setBusy(false)
  }
  return { form, wrong, busy, save }
}

type WafForm = ReturnType<typeof useWafForm>

function SaveFooter({ waf: { form, wrong, busy, save }, locked }: { readonly waf: WafForm; readonly locked: boolean }) {
  const { t } = useSecurityText()
  return (
    <CardFooter>
      {form.dirty && <Button variant="secondary" disabled={busy} onClick={form.discard}>{t('common.discard')}</Button>}
      <Button variant="primary" loading={busy} disabled={locked || !form.dirty || wrong !== null} onClick={() => void save()}>{t('common.save')}</Button>
    </CardFooter>
  )
}

const field = (form: LiveForm<Draft>, key: 'addresses' | 'paths' | 'programs') => ({ value: form.values[key], onChange: (text: string) => form.set(key, text) })

/** Who the websites never answer: addresses, paths nobody should ask for, and programs by the name they give. */
export function BlockedVisitors({ waf, locked }: { readonly waf: WafForm; readonly locked: boolean }) {
  const { t } = useSecurityText()
  const { form, wrong } = waf
  return (
    <Card>
      <CardHeader title={t('xwhmSecurity.protection.blockedVisitors')} subtitle={t('xwhmSecurity.protection.blockedVisitorsHint')} />
      <CardBody>
        <div className="space-y-6">
          <LiveFormNotice form={form} />
          <div className="grid gap-6 @min-[50rem]/page:grid-cols-3">
            <ListTextareaField label={t('xwhmSecurity.protection.listAddresses')} hint={t('xwhmSecurity.protection.listAddressesHint')} rows={5} disabled={locked}
              {...field(form, 'addresses')} error={wrong ? t('xwhmSecurity.protection.notAnAddress', { value: wrong }) : undefined}
              placeholder={'203.0.113.44\n198.51.100.0/24'} />
            <ListTextareaField label={t('xwhmSecurity.protection.listPaths')} hint={t('xwhmSecurity.protection.listPathsHint')} rows={5} disabled={locked}
              {...field(form, 'paths')} placeholder={'/xmlrpc.php\n/old-admin'} />
            <ListTextareaField label={t('xwhmSecurity.protection.listPrograms')} hint={t('xwhmSecurity.protection.listProgramsHint')} rows={5} disabled={locked}
              {...field(form, 'programs')} placeholder="example-bot" />
          </div>
          <div className="ds-field">
            <span className="text-[14px] leading-(--ds-lh-14) font-medium text-text" aria-hidden="true">{t('xwhmSecurity.protection.theirAnswer')}</span>
            <Segmented label={t('xwhmSecurity.protection.theirAnswer')} value={form.values.answer} disabled={locked} onChange={answer => form.set('answer', answer)}
              options={[{ value: '403', label: t('xwhmSecurity.protection.answerPage') }, { value: '444', label: t('xwhmSecurity.protection.answerNothing') }]} />
            <p className="text-[13px] leading-(--ds-lh-13) text-text-2">
              {form.values.answer === '444' ? t('xwhmSecurity.protection.answerNothingHint') : t('xwhmSecurity.protection.answerPageHint')}
            </p>
          </div>
        </div>
      </CardBody>
      <SaveFooter waf={waf} locked={locked} />
    </Card>
  )
}

/** How fast one visitor may ask, and how much may be sent. */
export function WafLimits({ waf, view, floodRate, locked }: {
  readonly waf: WafForm
  readonly view: WafView
  /** The requests per second the flood limits allow one visitor; null when they set none. */
  readonly floodRate: number | null
  readonly locked: boolean
}) {
  const { t } = useSecurityText()
  const { form } = waf
  const { rate, burst } = form.values
  return (
    <Card>
      <CardHeader title={t('xwhmSecurity.protection.tabLimits')} subtitle={t('xwhmSecurity.protection.limitsHint')} />
      <CardBody>
        <div className="space-y-6">
          <LiveFormNotice form={form} />
          <div className="grid gap-6 @min-[44rem]/page:grid-cols-2">
            <RangeField label={t('xwhmSecurity.protection.limitWeb')} unit={t('xwhmSecurity.protection.perSecond')} hint={t('xwhmSecurity.protection.wafRateHint')}
              value={rate} base={null} start={floodRate ?? 45} min={1} max={100_000} reach={500} disabled={locked} onChange={next => form.set('rate', next)} />
            <RangeField label={t('xwhmSecurity.protection.limitWebBurst')} unit={t('xwhmSecurity.protection.atOnce')}
              hint={rate === null ? t('xwhmSecurity.protection.wafBurstNeedsRate') : t('xwhmSecurity.protection.limitWebBurstHint')}
              value={rate === null ? null : burst} base={rate === null ? null : 0} start={(floodRate ?? 45) * 2} min={0} max={100_000} reach={1000}
              disabled={locked || rate === null} onChange={next => form.set('burst', next)} />
          </div>
          <div className="grid gap-6 border-t border-line pt-6 @min-[44rem]/page:grid-cols-2">
            <div className="ds-field min-w-0">
              <span className="text-[14px] leading-(--ds-lh-14) font-medium text-text">{t('xwhmSecurity.protection.floodRate')}</span>
              <div className="flex min-h-10 flex-wrap items-center gap-x-3">
                <span className="text-text">{floodRate === null ? t('forms.noLimit') : t('xwhmSecurity.protection.floodRateIs', { count: floodRate })}</span>
                <Link to="/whm/security/firewall?tab=flood" className="inline-flex min-h-6 items-center text-accent underline underline-offset-2">
                  {t('xwhmSecurity.protection.openFlood')}
                </Link>
              </div>
              <p className="text-[13px] leading-(--ds-lh-13) text-text-2">{t('xwhmSecurity.protection.stricterHolds')}</p>
            </div>
            <LargestUpload mb={view.clientMaxBodyMb} />
          </div>
        </div>
      </CardBody>
      <SaveFooter waf={waf} locked={locked} />
    </Card>
  )
}
