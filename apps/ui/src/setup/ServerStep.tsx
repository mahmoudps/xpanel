import { AlertTriangle, CheckCircle2, RefreshCw, Cpu, XCircle } from 'lucide-react'
import { useState } from 'react'
import { Button } from '../components/Button.tsx'
import { formatBytes, formatNumber } from '../lib/formatters.ts'
import { loadNamespace, useI18n } from '../lib/i18n.tsx'
import type { Check, CheckState, Survey } from './api.ts'
import { StepCard } from './StepCard.tsx'

await loadNamespace('setup')

const MARKS: Record<CheckState, readonly [typeof CheckCircle2, string, string]> = {
  ok: [CheckCircle2, 'text-ok', 'border-line bg-surface'],
  warn: [AlertTriangle, 'text-warn', 'border-warn-line bg-warn-soft'],
  bad: [XCircle, 'text-bad', 'border-bad-line bg-bad-soft'],
}

/** What was measured on the server, before anything is asked. */
export function ServerStep({ survey, onNext, onMeasure }: { readonly survey: Survey; readonly onNext: () => void; readonly onMeasure: () => Promise<void> }) {
  const { t, locale } = useI18n()
  const [measuring, setMeasuring] = useState(false)
  const refused = survey.checks.some(check => check.state === 'bad')
  const warned = survey.checks.some(check => check.state === 'warn')
  const words = (check: Check) => Object.fromEntries(Object.entries(check.facts).map(([key, value]) =>
    [key, typeof value === 'number' ? key.endsWith('Bytes') ? formatBytes(value, locale) : formatNumber(value, locale) : value]))
  return (
    <StepCard
      icon={Cpu}
      title={t(refused ? 'setup.server.refused' : warned ? 'setup.server.warned' : 'setup.server.ready')}
      text={t(refused ? 'setup.server.refusedText' : warned ? 'setup.server.warnedText' : 'setup.server.readyText')}
      onNext={refused ? undefined : onNext}
      aside={
        <Button loading={measuring} onClick={() => { setMeasuring(true); void onMeasure().finally(() => setMeasuring(false)) }} leadingIcon={<RefreshCw className="size-4" />}>
          {t('setup.server.again')}
        </Button>
      }
    >
      <ul className="grid list-none gap-4 p-0 sm:grid-cols-2">
        {survey.checks.map(check => {
          const [Icon, tone, box] = MARKS[check.state]
          return (
            <li key={check.id} className={`flex min-w-0 items-start gap-3 rounded-control border p-4 ${box}`}>
              <Icon className={`mt-0.5 size-5 shrink-0 ${tone}`} aria-hidden="true" />
              <div className="min-w-0 wrap-anywhere">
                <h3 className="text-[14px] leading-(--ds-lh-14) font-semibold">{t(`setup.checks.${check.id}.title`)}<span className="sr-only"> — {t(`setup.checkStates.${check.state}`)}</span></h3>
                <p className="mt-1 text-[13px] leading-(--ds-lh-13) text-text-2">{t(`setup.checks.${check.id}.${check.reason}`, words(check))}</p>
              </div>
            </li>
          )
        })}
      </ul>
    </StepCard>
  )
}
