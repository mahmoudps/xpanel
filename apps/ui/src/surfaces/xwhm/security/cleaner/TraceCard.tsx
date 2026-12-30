import { BadgeCheck, Check, FileWarning, Send as SendIcon, UserRound } from 'lucide-react'
import { useState, type ReactNode } from 'react'
import { Link } from 'react-router'
import { Bdi, Button, Card, CardBody, CardHeader, Column, Columns, DateCell } from '../../../../components/index.ts'
import { apiGet, apiPost } from '../../../../lib/api-client.ts'
import { isolate } from '../../../../lib/formatters.ts'
import { useLiveResource } from '../../../../lib/live-resource.ts'
import { useSecurityText } from '../i18n.ts'
import '../messages.ts'
import type { Change } from '../protection/firewall.ts'
import { stopPrograms, type Trace, type TraceEvent, type TraceStep } from './cleaner.ts'

const ICONS = { request: SendIcon, appeared: FileWarning, opened: UserRound, cleaned: BadgeCheck } as const

/** What happened to a website, and one button for each thing that closes the way in. */
export function TraceCard({ domain, change, locked }: { readonly domain: string; readonly change: Change; readonly locked: boolean }) {
  const { t, locale, formatTs } = useSecurityText()
  const [busy, setBusy] = useState<number | null>(null)
  const { data, reload } = useLiveResource(
    signal => apiGet<Trace>(`/api/server/sec/cleaner/trace?domain=${encodeURIComponent(domain)}`, { signal }), { everyMs: 30_000 })
  if (!data || (data.events.length === 0 && data.steps.every(step => step.step !== 'update'))) return null

  const send = (path: string, body: object) => apiPost(`/api/server/sec/cleaner/${path}`, { domain, ...body })
  const text = (event: TraceEvent): ReactNode => {
    switch (event.kind) {
      case 'request': return t('xwhmSecurity.cleaner.eventRequest', { method: event.method, path: isolate(event.path, locale), ip: isolate(event.ip, locale), count: event.times })
      case 'appeared': return event.times > 1
        ? t('xwhmSecurity.cleaner.eventAppeared', { count: event.times }) : t('xwhmSecurity.cleaner.eventAppearedOne', { path: isolate(event.path ?? '', locale) })
      case 'opened': return t('xwhmSecurity.cleaner.eventOpened', { path: isolate(event.path, locale), count: event.times })
      case 'cleaned': return t('xwhmSecurity.cleaner.lastCleaned', { count: event.times })
    }
  }
  const act = async (index: number, step: TraceStep) => {
    setBusy(index)
    if (step.step === 'update') {
      await change(() => send('update', { install: step.install, ...(step.slug ? { slug: step.slug } : {}) }), t('xwhmSecurity.cleaner.updateStarted', { name: step.name }))
    } else if (step.step === 'media') {
      await change(() => stopPrograms(step), t('xwhmSecurity.cleaner.programsStopped'))
    } else {
      await change(() => send('keys', { install: step.install }), t('xwhmSecurity.cleaner.keysChanged'))
    }
    await reload()
    setBusy(null)
  }
  const steps = data.steps.map(step => step.step === 'update'
    ? { step, name: t('xwhmSecurity.cleaner.stepUpdate', { name: step.name }), note: t('xwhmSecurity.cleaner.stepVersions', { from: step.version, to: step.newest }), done: false }
    : step.step === 'media'
      ? { step, name: t('xwhmSecurity.cleaner.stepMedia'), note: <Bdi className="font-mono">{step.directory}</Bdi>, done: step.done }
      : { step, name: t('xwhmSecurity.cleaner.stepKeys'), note: t('xwhmSecurity.cleaner.stepKeysHint'), done: step.done })

  return (
    <Card>
      <CardHeader title={data.events.length > 0 ? t('xwhmSecurity.cleaner.howItGotIn') : t('xwhmSecurity.cleaner.keepItClosed')} />
      <CardBody>
        <Columns>
          {data.events.length > 0 && (
            <Column>
              <ol className="ds-steps">
                {data.events.map((event, index) => {
                  const Icon = ICONS[event.kind]
                  return (
                    <li key={index} data-state={event.kind === 'cleaned' ? undefined : 'seen'}>
                      <i><Icon className="size-3.5" aria-hidden="true" /></i>
                      <span className="min-w-0 text-text wrap-anywhere">{text(event)}
                        <span className="block text-[13px] leading-(--ds-lh-13) text-text-2"><DateCell>{formatTs(event.at)}</DateCell></span>
                      </span>
                    </li>
                  )
                })}
              </ol>
              {!data.logReaches && <p className="text-[13px] leading-(--ds-lh-13) text-text-2">{t('xwhmSecurity.cleaner.logTooShort')}</p>}
            </Column>
          )}
          <ul className="grid content-start gap-2">
            {steps.map(({ step, name, note, done }, index) => (
              <li key={index} className="flex flex-wrap items-center gap-x-4 gap-y-2 rounded-control border border-line px-4 py-2">
                <div className="min-w-0 grow basis-40 wrap-anywhere">
                  <p className="text-[14px] leading-(--ds-lh-14) text-text">{name}</p>
                  <p className="text-[13px] leading-(--ds-lh-13) text-text-2">{note}</p>
                </div>
                {done
                  ? <span className="flex items-center gap-2 text-[14px] leading-(--ds-lh-14) text-ok"><Check className="size-4" aria-hidden="true" />{t('xwhmSecurity.cleaner.done')}</span>
                  : <Button variant="secondary" size="sm" disabled={locked || busy !== null} loading={busy === index} aria-label={`${t('xwhmSecurity.cleaner.doIt')}: ${name}`}
                      onClick={() => void act(index, step)}>{t('xwhmSecurity.cleaner.doIt')}</Button>}
              </li>
            ))}
            <li className="px-4 py-2 text-[13px] leading-(--ds-lh-13) text-text-2">
              {t('xwhmSecurity.cleaner.passwordsHint')} <Link to="/whm/accounts" className="font-medium text-accent underline">{t('xwhmSecurity.cleaner.openAccounts')}</Link>
            </li>
          </ul>
        </Columns>
      </CardBody>
    </Card>
  )
}
