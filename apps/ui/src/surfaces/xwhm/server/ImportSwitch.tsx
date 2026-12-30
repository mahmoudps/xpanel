import { useState } from 'react'
import { Bdi, Button, CodeBlock, Drawer, ErrorState, IsolatedText, Skeleton, StatusBadge, useToast } from '../../../components/index.ts'
import { apiGet, apiPatch } from '../../../lib/api-client.ts'
import { formatDateTime } from '../../../lib/formatters.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import type { LocaleCode } from '../../../lib/types.ts'
import { extractErrorInfo, formatCount } from './shared.tsx'
import './messages.ts'

interface Step {
  readonly id: string
  readonly server: 'old' | 'here'
  readonly text: string
  readonly commands: readonly string[]
}

interface Check {
  readonly id: string
  readonly state: 'passed' | 'attention' | 'unverified'
  readonly detail: string
  readonly subjects: readonly string[]
}

export interface SwitchPlan {
  readonly account: string
  readonly source: string
  readonly here: string
  readonly switchedAt: string | null
  readonly tasks: number
  readonly written: {
    readonly files: number
    /** Null when the host could not count them. */
    readonly tables: number | null
    readonly mail: readonly { readonly mailbox: string; readonly messages: number }[]
  } | null
  readonly checks: readonly Check[]
  readonly steps: readonly Step[]
  readonly back: readonly Step[]
}

const STEP = {
  mail: 'xwhmServer.importSwitch.stepMail',
  close: 'xwhmServer.importSwitch.stepClose',
  sync: 'xwhmServer.importSwitch.stepSync',
  'hand-on': 'xwhmServer.importSwitch.stepHandOn',
  switch: 'xwhmServer.importSwitch.stepSwitch',
  dns: 'xwhmServer.importSwitch.stepDns',
  check: 'xwhmServer.importSwitch.stepCheck',
  renew: 'xwhmServer.importSwitch.stepRenew',
  carry: 'xwhmServer.importSwitch.stepCarry',
  open: 'xwhmServer.importSwitch.stepOpen',
  'dns-back': 'xwhmServer.importSwitch.stepDnsBack',
  'switch-back': 'xwhmServer.importSwitch.stepSwitchBack',
} as const

const CHECK = {
  copy: ['xwhmServer.importSwitch.checkCopy', 'xwhmServer.importSwitch.checkCopyHelp'],
  certificates: ['xwhmServer.importSwitch.checkCertificates', 'xwhmServer.importSwitch.checkCertificatesHelp'],
  'front-server': ['xwhmServer.importSwitch.checkFrontServer', 'xwhmServer.importSwitch.checkFrontServerHelp'],
} as const

const TONE = { passed: 'ok', attention: 'warn', unverified: 'neutral' } as const
const STATE = {
  passed: 'xwhmServer.importSwitch.passed',
  attention: 'xwhmServer.importSwitch.attention',
  unverified: 'xwhmServer.importSwitch.unverified',
} as const

const has = <T extends object>(map: T, id: string): id is Extract<keyof T, string> => id in map

function Steps({ plan, steps, locale }: { readonly plan: SwitchPlan; readonly steps: readonly Step[]; readonly locale: LocaleCode }) {
  const values = { account: plan.account, source: plan.source, here: plan.here }
  return (
    <ol className="grid min-w-0 gap-6">
      {steps.map((step, i) => (
        <li key={step.id} className="grid min-w-0 gap-2">
          <p className="flex flex-wrap items-center gap-2 text-[13px] font-medium text-text">
            <span className="tabular-nums">{formatCount(i + 1, locale)}.</span>
            <StatusBadge
              tone="neutral"
              label={translate(locale, step.server === 'old' ? 'xwhmServer.importSwitch.onOld' : 'xwhmServer.importSwitch.onHere')}
            />
          </p>
          <p className="text-[13px] leading-(--ds-lh-13) text-text-2">
            <IsolatedText
              text={has(STEP, step.id) ? translate(locale, STEP[step.id], values) : step.text}
              tokens={[plan.account, plan.source, plan.here, '.htaccess', '.user.ini', 'whmapi1 unsuspendacct', 'DNS']}
            />
          </p>
          {step.commands.length > 0 && <CodeBlock language="bash" code={step.commands.join('\n')} />}
        </li>
      ))}
    </ol>
  )
}

/** What stands in the way of the switch, its steps on both servers, and the way back. */
export function SwitchReview({ plan }: { readonly plan: SwitchPlan }) {
  const { locale } = useI18n()
  const messages = plan.written?.mail.reduce((sum, box) => sum + box.messages, 0) ?? 0
  return (
    <div className="grid min-w-0 gap-8">
      <section className="grid min-w-0 gap-4">
        <h3 className="text-[15px] font-semibold text-text">{translate(locale, 'xwhmServer.importSwitch.checks')}</h3>
        <ul className="grid min-w-0 gap-4">
          {plan.checks.map((check, i) => {
            const [name, help] = has(CHECK, check.id) ? CHECK[check.id] : [null, null]
            return (
              <li key={i} className="grid min-w-0 grid-cols-[minmax(0,1fr)_auto] items-start gap-x-4 gap-y-1">
                <span className="wrap-anywhere text-[13px] font-medium text-text">
                  {name ? translate(locale, name) : <Bdi>{check.subjects[0]}</Bdi>}
                </span>
                <StatusBadge tone={TONE[check.state]} label={translate(locale, STATE[check.state])} />
                {check.state !== 'passed' && (
                  <span className="wrap-anywhere col-span-2 text-[13px] leading-(--ds-lh-13) text-text-2">
                    {help ? translate(locale, help) : check.detail}
                    {help && check.subjects.length > 0 && <Bdi className="block font-mono">{check.subjects.join(', ')}</Bdi>}
                  </span>
                )}
              </li>
            )
          })}
        </ul>
      </section>
      {plan.switchedAt ? (
        <p className="text-[13px] leading-(--ds-lh-13) text-text-2">
          {translate(locale, 'xwhmServer.importSwitch.since')} <Bdi>{formatDateTime(plan.switchedAt, locale)}</Bdi>
          {plan.written && <>
            {' · '}
            {translate(locale, 'xwhmServer.importSwitch.written', {
              files: formatCount(plan.written.files, locale),
              messages: formatCount(messages, locale),
              tables: plan.written.tables === null ? '?' : formatCount(plan.written.tables, locale),
            })}
          </>}
        </p>
      ) : (
        <section className="grid min-w-0 gap-4">
          <h3 className="text-[15px] font-semibold text-text">{translate(locale, 'xwhmServer.importSwitch.steps')}</h3>
          {plan.steps.length > 0
            ? <Steps plan={plan} steps={plan.steps} locale={locale} />
            : <p className="text-[13px] leading-(--ds-lh-13) text-text-2">{translate(locale, 'xwhmServer.importSwitch.otherPanel')}</p>}
        </section>
      )}
      {plan.back.length > 0 && (
        <details className="min-w-0" open={Boolean(plan.switchedAt)}>
          <summary className="min-h-11 cursor-pointer content-center text-[15px] font-semibold text-text sm:min-h-8">
            {translate(locale, 'xwhmServer.importSwitch.wayBack')}
          </summary>
          <div className="pt-4"><Steps plan={plan} steps={plan.back} locale={locale} /></div>
        </details>
      )}
    </div>
  )
}

interface Props {
  readonly item: { readonly id: string; readonly revision: string } | null
  readonly onClose: () => void
  readonly onChanged: () => Promise<unknown>
}

export function ImportSwitch({ item, onClose, onChanged }: Props) {
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const [saving, setSaving] = useState(false)
  const id = item?.id ?? null
  const { data: plan, loading, error, reload } = useLiveResource(
    async (signal): Promise<SwitchPlan | null> =>
      id ? apiGet<SwitchPlan>(`/api/transfers/cpanel-imports/switch/${id}`, { signal }) : null,
    // Each read opens the sites once the account runs here: only the person asks for another.
    { deps: [id], everyMs: null, topics: [] },
  )

  async function record(action: 'switch' | 'switch-back') {
    if (!item) return
    setSaving(true)
    try {
      await apiPatch(`/api/transfers/cpanel-imports/${item.id}`, { action, expectedRevision: item.revision })
      pushToast({
        title: translate(locale, action === 'switch' ? 'xwhmServer.importSwitch.runsHere' : 'xwhmServer.importSwitch.runsThere'),
        tone: 'ok',
      })
      await Promise.all([onChanged(), reload()])
    } catch (e) {
      pushToast({ title: extractErrorInfo(e, locale).message, tone: 'bad' })
    } finally {
      setSaving(false)
    }
  }

  const action = plan?.switchedAt ? 'switch-back' : 'switch'
  return (
    <Drawer
      open={item !== null}
      onOpenChange={open => { if (!open) onClose() }}
      title={translate(locale, 'xwhmServer.importSwitch.title', { account: plan?.account ?? '' })}
      description={translate(locale, 'xwhmServer.importSwitch.description')}
      busy={saving}
      footer={<>
        <Button variant="secondary" onClick={onClose} disabled={saving}>{t('common.close')}</Button>
        <Button variant="primary" loading={saving} disabled={!plan} onClick={() => void record(action)}>
          {translate(locale, action === 'switch' ? 'xwhmServer.importSwitch.recordHere' : 'xwhmServer.importSwitch.recordThere')}
        </Button>
      </>}
    >
      {plan ? <SwitchReview plan={plan} />
        : error ? <ErrorState message={extractErrorInfo(error, locale).message} onRetry={() => void reload()} />
          : loading ? <Skeleton className="h-64 w-full" /> : null}
    </Drawer>
  )
}
