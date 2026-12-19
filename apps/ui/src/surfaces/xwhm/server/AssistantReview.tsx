import { useState } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Card, CardBody, CardHeader } from '../../../components/Card.tsx'
import { Field } from '../../../components/Field.tsx'
import { Select } from '../../../components/Select.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { formatNumber } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { healthCheckLabel, healthStateBadge } from '../monitoring/i18n.ts'
import type { ServerHealthCheckId, ServerHealthState } from '../monitoring/types.ts'
import type { AssistantSnapshot } from './assistant.ts'
import { formatTimestamp } from './shared.tsx'

interface Measurement {
  state: ServerHealthState
  value: number | null
  affected: number | null
  omitted: number
}

interface ErrorWindow {
  current: number
  previous: number
  critical: number
}

type Source = 'kernel' | 'panel' | 'web' | 'database' | 'mail' | 'dns' | 'ssh'
interface Journal {
  partial: boolean
  groups: Partial<Record<Source, ErrorWindow>>
}

interface Report {
  journal: Journal | null
  checks: Partial<Record<ServerHealthCheckId, Measurement>>
}

export interface Review {
  at: string
  scheduled: boolean
  report: Report | null
}

function ErrorGroups({ journal }: { journal: Journal | null }) {
  const { t, locale } = useI18n()
  if (!journal) return <p role="status">{t('serverAssistant.local.noJournal')}</p>
  const groups = Object.entries(journal.groups).sort((a, b) => b[1].critical - a[1].critical || b[1].current - a[1].current)
  return (
    <div className="space-y-4">
      {journal.partial && <p role="status" className="text-warn">{t('serverAssistant.local.partial')}</p>}
      {!groups.length && !journal.partial && <p>{t('serverAssistant.local.quiet')}</p>}
      <div className="grid gap-4 md:grid-cols-2">
        {groups.map(([id, row]) => {
          const trend = row.current > row.previous ? 'higher' : row.current < row.previous ? 'lower' : 'same'
          return (
            <section key={id} className="space-y-4 rounded-control border border-line p-4">
              <div className="flex flex-wrap items-center gap-2">
                <h3 className="font-semibold">{t(`serverAssistant.local.source.${id}`)}</h3>
                {!journal.partial && <StatusBadge tone={trend === 'higher' ? 'warn' : 'neutral'}
                  label={t(`serverAssistant.local.${trend}`)} />}
              </div>
              <dl className="grid grid-cols-2 gap-4 sm:grid-cols-3">
                {(['current', 'previous', 'critical'] as const).map(key => (
                  <div key={key} className="space-y-2">
                    <dt className="text-[13px] text-text-2">{t(`serverAssistant.local.${key}`)}</dt>
                    <dd><Bdi className="tabular-nums">{formatNumber(row[key], locale)}</Bdi></dd>
                  </div>
                ))}
              </dl>
              {row.current > 0 && <p className="text-[13px]">{t(`serverAssistant.local.action.${id}`)}</p>}
            </section>
          )
        })}
      </div>
    </div>
  )
}

const priority = { problem: 0, warning: 1, unavailable: 2, ok: 3 }

function Measurements({ checks }: { checks: Report['checks'] }) {
  const { t, locale } = useI18n()
  const rows = (Object.keys(checks) as ServerHealthCheckId[]).sort((a, b) => priority[checks[a]!.state] - priority[checks[b]!.state])
  if (!rows.length) return <p role="status">{t('serverAssistant.local.noHealth')}</p>
  return (
    <dl className="grid gap-4 md:grid-cols-2 xl:grid-cols-3">
      {rows.map(id => {
        const row = checks[id]!
        return (
          <div className="space-y-2 rounded-control border border-line p-4" key={id}>
            <dt className="font-semibold">{healthCheckLabel(id, locale)}</dt>
            <dd className="flex flex-wrap items-center gap-2">
              <StatusBadge {...healthStateBadge(row.state, locale)} />
              {row.value !== null && <Bdi className="tabular-nums">{formatNumber(row.value, locale, { maximumFractionDigits: 2 })}{id !== 'load' && '%'}</Bdi>}
              {row.affected !== null && row.affected > 0 && <span>{t('serverAssistant.local.affected', { count: formatNumber(row.affected, locale) })}</span>}
              {row.omitted > 0 && <span>{t('serverAssistant.local.incomplete')}</span>}
            </dd>
            {row.state !== 'ok' && (
              <dd className="text-[13px]">{row.state === 'unavailable'
                ? t('serverAssistant.local.unread')
                : t(`serverAssistant.local.advice.${id}`)}</dd>
            )}
          </div>
        )
      })}
    </dl>
  )
}

export function AssistantReview({ snapshot, busy, running, run, configure }: {
  snapshot: AssistantSnapshot
  busy: boolean
  running: boolean
  run: () => void
  configure: () => void
}) {
  const { locale, t } = useI18n()
  const { reviews, settings: { review } } = snapshot
  const [selected, setSelected] = useState('')
  const entry = reviews.find(r => r.at === selected) ?? reviews[0]
  return (
    <div className="space-y-6">
      <Card>
        <CardHeader title={t('serverAssistant.local.title')} subtitle={t('serverAssistant.local.privacy')} />
        <CardBody className="space-y-4">
          <div className="flex flex-wrap gap-4 items-center">
            <Button variant="primary" loading={running} disabled={busy} onClick={() => { setSelected(''); run() }}>
              {running ? t('serverAssistant.local.running') : t('serverAssistant.local.run')}
            </Button>
            <Button onClick={configure}>{t('serverAssistant.local.configure')}</Button>
            <span>{review.enabled ? t('serverAssistant.local.interval', { hours: formatNumber(review.everyHours, locale) })
              : t('serverAssistant.local.manual')}</span>
          </div>
          {review.share && <p role="status">{t('serverAssistant.local.sharing')}</p>}
          {entry && (
            <Field label={t('serverAssistant.local.report')}>
              {({ id }) => <Select id={id} value={entry.at} onValueChange={setSelected} options={reviews.map(r => ({
                value: r.at, label: formatTimestamp(r.at, locale) + ' · ' + t(r.scheduled ? 'serverAssistant.local.scheduled' : 'serverAssistant.local.requested'),
              }))} />}
            </Field>
          )}
          {!entry && <p>{t('serverAssistant.local.empty')}</p>}
          {entry && !entry.report && <p role="status">{t('serverAssistant.local.failed')}</p>}
        </CardBody>
      </Card>
      {entry?.report && <>
        <Card>
          <CardHeader title={t('serverAssistant.local.logs')} subtitle={t('serverAssistant.local.windows')} />
          <CardBody><ErrorGroups journal={entry.report.journal} /></CardBody>
        </Card>
        <Card>
          <CardHeader title={t('serverAssistant.local.health')} subtitle={t('serverAssistant.local.units')} />
          <CardBody><Measurements checks={entry.report.checks} /></CardBody>
        </Card>
      </>}
    </div>
  )
}
