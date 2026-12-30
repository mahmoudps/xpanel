import { ShieldAlert } from 'lucide-react'
import { useId, useState } from 'react'
import { Bdi, Button, Dialog, Form, Segmented, Switch, useForm } from '../../../../components/index.ts'
import { apiDelete, apiPost } from '../../../../lib/api-client.ts'
import { useSecurityText } from '../i18n.ts'
import type { Attack } from '../flood-policy.ts'
import '../messages.ts'
import { ListTextareaField } from '../shared.tsx'
import { linesOf, type Change } from './firewall.ts'

const MINUTES = ['30', '60', '240', '1440'] as const

/** Says that the attack mode runs, until when, and ends it. */
export function AttackBand({ attack, change }: { readonly attack: Attack; readonly change: Change }) {
  const { t, formatTs } = useSecurityText()
  const [busy, setBusy] = useState(false)
  return (
    <div className="flex flex-wrap items-center gap-4 rounded-card border border-accent-line bg-accent-soft p-4">
      <ShieldAlert className="size-5 shrink-0 text-accent" aria-hidden="true" />
      <div className="min-w-0 grow basis-64 text-[14px] leading-(--ds-lh-14)" role="status">
        <p className="font-semibold text-text">{t('xwhmSecurity.protection.attackRuns')}</p>
        <p className="text-text-2" data-ds-ts="true">
          {t('xwhmSecurity.protection.attackUntil')} <Bdi className="whitespace-nowrap">{formatTs(attack.untilMs)}</Bdi>
          {attack.checkVisitors && ` · ${t('xwhmSecurity.protection.visitorsAreChecked')}`}
        </p>
      </div>
      <Button variant="secondary" loading={busy} onClick={() => {
        setBusy(true)
        void change(() => apiDelete('/api/firewall/attack'), t('xwhmSecurity.protection.attackEnded')).then(() => setBusy(false))
      }}>
        {t('xwhmSecurity.protection.endAttack')}
      </Button>
    </div>
  )
}

/** Holds the strictest limits for a while and, where the web server can, lets every visitor prove a browser first. */
export function AttackDialog({ visitorCheck, change, onClose }: {
  /** Whether this web server can check visitors; undefined when it was not read. */
  readonly visitorCheck: boolean | undefined
  readonly change: Change
  readonly onClose: () => void
}) {
  const { t } = useSecurityText()
  const id = useId()
  const form = useForm()
  const [minutes, setMinutes] = useState<typeof MINUTES[number]>('60')
  const [check, setCheck] = useState(false)
  const [open, setOpen] = useState('')
  const [busy, setBusy] = useState(false)
  const names = {
    30: t('xwhmSecurity.protection.halfHour'), 60: t('xwhmSecurity.protection.oneHour'),
    240: t('xwhmSecurity.protection.fourHours'), 1440: t('xwhmSecurity.protection.oneDay'),
  }
  return (
    <Dialog open onOpenChange={next => { if (!next) onClose() }} busy={busy} title={t('xwhmSecurity.protection.attackMode')}
      description={t('xwhmSecurity.protection.attackHint')}
      footer={<>
        <Button variant="secondary" disabled={busy} onClick={onClose}>{t('common.cancel')}</Button>
        <Button variant="primary" type="submit" form={id} loading={busy}>{t('xwhmSecurity.protection.startAttack')}</Button>
      </>}>
      <Form id={id} form={form} onSubmit={event => {
        event.preventDefault()
        setBusy(true)
        void change(
          () => apiPost('/api/firewall/attack', { minutes: Number(minutes), checkVisitors: check, openSites: check ? linesOf(open) : [] }),
          t('xwhmSecurity.protection.attackStarted'),
        ).then(ok => { setBusy(false); if (ok) onClose() })
      }}>
        <div className="ds-form">
          <div className="ds-field">
            <span className="text-[14px] leading-(--ds-lh-14) font-medium text-text" aria-hidden="true">{t('xwhmSecurity.protection.forHowLong')}</span>
            <Segmented label={t('xwhmSecurity.protection.forHowLong')} value={minutes} onChange={setMinutes}
              options={MINUTES.map(value => ({ value, label: names[value] }))} />
          </div>
          <Switch checked={check} onCheckedChange={setCheck} disabled={visitorCheck !== true} label={t('xwhmSecurity.protection.checkVisitors')}
            description={visitorCheck === false ? t('xwhmSecurity.protection.checkNotHere')
              : visitorCheck === undefined ? t('xwhmSecurity.protection.checkNotRead') : t('xwhmSecurity.protection.checkHint')} />
          {check && (
            <ListTextareaField label={t('xwhmSecurity.protection.openSites')} hint={t('xwhmSecurity.protection.openSitesHint')}
              value={open} onChange={setOpen} placeholder="api.example.com" rows={3} />
          )}
        </div>
      </Form>
    </Dialog>
  )
}
