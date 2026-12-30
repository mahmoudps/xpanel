import { BadgeCheck, Bug, Check, CircleMinus, Eye, type LucideIcon } from 'lucide-react'
import { useState } from 'react'
import { Bdi, Card, CardBody, CardHeader, ScrollRegion } from '../../../../components/index.ts'
import { formatDateTime } from '../../../../lib/formatters.ts'
import { useSecurityText } from '../i18n.ts'
import '../messages.ts'
import { scaleEnd } from '../protection/history.ts'
import { counted, inOrder, STATES, type Day, type SiteState, type SiteSummary } from './cleaner.ts'
import { useCleanerWords } from './words.ts'

const ICONS: Readonly<Record<SiteState, LucideIcon>> = { infected: Bug, look: Eye, cleaned: BadgeCheck, unchecked: CircleMinus, clean: Check }

/** Every website as one tile, those that need a hand first; a search names them. */
export function WebsiteMap({ sites, open, onOpen }: {
  readonly sites: readonly SiteSummary[]
  readonly open: string | null
  readonly onOpen: (domain: string) => void
}) {
  const { t, formatNum } = useSecurityText()
  const words = useCleanerWords()
  const [query, setQuery] = useState('')
  const counts = counted(sites)
  const shown = inOrder(sites, query)
  const named = query.trim() !== '' || sites.length <= 8
  return (
    <Card>
      <CardHeader title={t('xwhmSecurity.cleaner.allWebsites')} subtitle={(
        <ul className="ds-tiles__legend">
          {STATES.filter(state => counts[state] > 0).map(state => {
            const Icon = ICONS[state]
            return <li key={state} data-state={state}><Icon className="size-4" aria-hidden="true" />{words.state(state)} {formatNum(counts[state])}</li>
          })}
        </ul>
      )} />
      <CardBody>
        <ScrollRegion label={t('xwhmSecurity.cleaner.allWebsites')} count={shown.length} query={query} onQuery={setQuery}>
          <ul className="ds-tiles" data-named={named || undefined}>
            {shown.map(site => {
              const Icon = ICONS[site.state]
              return (
                <li key={site.domain}>
                  <button type="button" data-state={site.state} aria-pressed={site.domain === open} title={named ? undefined : site.domain}
                    aria-label={`${site.domain}: ${words.state(site.state)}`} onClick={() => onOpen(site.domain)}>
                    <Icon className="size-4 shrink-0" aria-hidden="true" />
                    {named && <Bdi className="min-w-0 truncate">{site.domain}</Bdi>}
                  </button>
                </li>
              )
            })}
          </ul>
        </ScrollRegion>
      </CardBody>
    </Card>
  )
}

/** The harmful files found on each of the last 30 days. */
export function FoundChart({ days }: { readonly days: readonly Day[] }) {
  const { t, locale, formatNum } = useSecurityText()
  const [at, setAt] = useState<number | null>(null)
  const total = days.reduce((all, day) => all + day.found, 0)
  const end = scaleEnd(Math.max(...days.map(day => day.found), 1))
  const last = days.length - 1
  const text = (index: number) => {
    const day = days[index]
    return day ? `${formatDateTime(`${day.day}T00:00:00Z`, locale).slice(0, 10)}: ${formatNum(day.found)}` : ''
  }
  return (
    <section className="ds-card ds-card--flush ds-explore__chart grid-rows-[auto_minmax(176px,1fr)_18px]" aria-label={t('xwhmSecurity.cleaner.foundEachDay')}>
      <p className="ds-explore__head">
        <b>{formatNum(total)}</b><span>{t('xwhmSecurity.cleaner.foundIn30Days', { count: total })}</span>
      </p>
      <div className="ds-explore__scale" aria-hidden="true"><span>{formatNum(end)}</span><span>{formatNum(end / 2)}</span><span>0</span></div>
      <div className="ds-explore__plot" dir="ltr" tabIndex={0} role="slider" aria-label={t('xwhmSecurity.cleaner.foundEachDay')}
        aria-valuemin={0} aria-valuemax={last} aria-valuenow={at ?? last} aria-valuetext={text(at ?? last)}
        onBlur={() => setAt(null)} onPointerLeave={() => setAt(null)}
        onPointerMove={event => {
          const box = event.currentTarget.getBoundingClientRect()
          setAt(Math.max(0, Math.min(Math.floor((event.clientX - box.left) / box.width * days.length), last)))
        }}
        onKeyDown={event => {
          const now = at ?? last
          const to = { ArrowLeft: now - 1, ArrowRight: now + 1, Home: 0, End: last }[event.key]
          if (to === undefined) return
          setAt(Math.max(0, Math.min(to, last)))
          event.preventDefault()
        }}>
        {days.map((day, index) => (
          <span key={day.day} className="ds-explore__column" data-on={index === at || undefined}>
            <svg aria-hidden="true">
              {day.found > 0 && <rect width="100%" height="100%" rx="4" y={`${100 - day.found / end * 100}%`} />}
            </svg>
            {index === at && (
              <span className="ds-explore__tip" aria-hidden="true" data-side={index < days.length / 3 ? 'start' : index >= days.length * 2 / 3 ? 'end' : undefined}>
                <span>{day.day}</span><b>{formatNum(day.found)}</b>
              </span>
            )}
          </span>
        ))}
      </div>
      <div className="ds-explore__times" dir="ltr" aria-hidden="true">
        {days.map((day, index) => <span key={day.day}>{index % 10 === 1 && <span>{day.day.slice(5)}</span>}</span>)}
      </div>
    </section>
  )
}
