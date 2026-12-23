import type { ReactNode } from 'react'
import { Bdi } from '../components/Bdi.tsx'
import { Card } from '../components/Card.tsx'
import { formatBytes, formatNumber } from '../lib/formatters.ts'
import { loadNamespace, useI18n } from '../lib/i18n.tsx'
import type { Choices, Survey } from './api.ts'
import { SERVICES } from './ServicesStep.tsx'

await loadNamespace('setup')

/** Beside every step: what was measured, then each choice as it is made. */
export function SummaryCard({ survey, choices, reached }: { readonly survey: Survey; readonly choices: Choices; readonly reached: number }) {
  const { t, locale } = useI18n()
  const chosen = SERVICES.filter(({ id }) => choices[id] && !survey.unavailable.includes(id)).map(({ id }) => t(`setup.services.${id}.name`))
  const rows: readonly (readonly [string, ReactNode])[] = [
    ['system', <Bdi key="s">{survey.system}</Bdi>],
    ['size', t('setup.summary.sizeValue', { cpus: formatNumber(survey.processors, locale), count: survey.processors, memory: formatBytes(survey.memoryBytes, locale) })],
    ['disk', <Bdi key="d">{formatBytes(survey.diskFreeBytes, locale)}</Bdi>],
    ['address', <Bdi key="a">{survey.addresses[0] ?? '—'}</Bdi>],
    ...(reached >= 1 && choices.hostname ? [['name', <Bdi key="n">{choices.hostname}</Bdi>], ['certificate', t(choices.certificate ? 'setup.summary.certificateNow' : 'setup.summary.certificateLater')]] as const : []),
    ...(reached >= 2 ? [['services', chosen.length ? new Intl.ListFormat(locale, { type: 'unit' }).format(chosen) : t('common.none')], ['php', <Bdi key="p">{choices.php}</Bdi>]] as const : []),
  ]
  return (
    <Card role="region" aria-labelledby="setup-summary" className="lg:sticky lg:top-24">
      <h2 id="setup-summary" className="text-[16px] leading-(--ds-lh-16) font-semibold">{t('setup.summary.title')}</h2>
      <dl className="mt-4 grid grid-cols-2 gap-4 border-t border-line pt-4 lg:grid-cols-1">
        {rows.map(([id, value]) => (
          <div key={id} className="min-w-0 space-y-2 wrap-anywhere">
            <dt className="text-[12px] leading-(--ds-lh-12) font-medium text-muted">{t(`setup.summary.${id}`)}</dt>
            <dd className="text-[14px] leading-(--ds-lh-14) font-medium">{value}</dd>
          </div>
        ))}
      </dl>
    </Card>
  )
}
