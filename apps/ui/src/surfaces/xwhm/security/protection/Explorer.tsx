import { EyeOff, Plus, Trash2, X } from 'lucide-react'
import { useId, useState, type KeyboardEvent, type PointerEvent, type ReactNode } from 'react'
import { Bdi, Button, Dialog, Field, Form, Input, ShareBar } from '../../../../components/index.ts'
import { formatDateTime } from '../../../../lib/formatters.ts'
import { useSecurityText } from '../i18n.ts'
import '../messages.ts'
import {
  isViews, sameFilters, scaleEnd, spanOf, useRemembered, withFilter,
  type Counted, type Filter, type History, type Span, type View,
} from './history.ts'

/** One way to group what was stopped: by port, by country, by site. */
export interface Side {
  /** The name of the field in a filter. */
  readonly field: string
  readonly label: string
  readonly values: readonly Counted[]
  readonly name: (value: string) => string
  /** A value of a machine: an address, a port, a domain. */
  readonly technical?: boolean
}

export interface ExplorerProps {
  /** Names the saved views of the page. */
  readonly page: string
  readonly title: string
  readonly history: History | null
  /** The count of the period before; null when it is not kept or not read. */
  readonly before: number | null
  /** The counts that make up a column, from its foot upwards; what `quiet` names is lighter. */
  readonly parts: readonly { readonly id: string; readonly label: string; readonly quiet?: boolean }[]
  readonly span: Span
  readonly zoomed: boolean
  /** Null returns to the time range of the page. */
  readonly onZoom: (span: Span | null) => void
  readonly filters: readonly Filter[]
  readonly onFilters: (filters: readonly Filter[]) => void
  readonly views: readonly View[]
  readonly sides: readonly Side[]
}

const VIEWS_KEPT = 12
const NO_VIEWS: readonly View[] = []

/** Date and time of an hour, apart, in UTC as everywhere in the panel. */
function clockOf(at: string, locale: Parameters<typeof formatDateTime>[1]) {
  const [, day = '', time = ''] = /\d{4}-(\d\d-\d\d) (\d\d:\d\d)/.exec(formatDateTime(at, locale)) ?? []
  return { day, time }
}

/**
 * What was stopped, over time and by its busiest values. A press on a value keeps only it, the eye beside it leaves it
 * out, and a drag over the columns looks closer; filters worth keeping become a view.
 */
export function Explorer({
  page, title, history, before, parts, span, zoomed, onZoom, filters, onFilters, views, sides,
}: ExplorerProps) {
  const { t, locale, formatNum } = useSecurityText()
  const chart = useId()
  const [own, setOwn] = useRemembered<readonly View[]>(`${page}_views`, NO_VIEWS, isViews)
  const [by, setBy] = useState(sides[0]?.field ?? '')
  const [at, setAt] = useState<number | null>(null)
  const [from, setFrom] = useState<number | null>(null)
  const [naming, setNaming] = useState<string | null>(null)

  const columns = history?.columns ?? []
  const partsOf = (index: number) => parts.map(part => ({ ...part, hits: columns[index]?.values[part.id] ?? 0 }))
  const sums = columns.map((_, index) => partsOf(index).reduce((all, part) => all + part.hits, 0))
  const total = sums.reduce((all, hits) => all + hits, 0)
  const end = scaleEnd(Math.max(...sums, 1))
  const side = sides.find(one => one.field === by) ?? sides[0]
  const most = side?.values[0]?.hits ?? 1
  const quiet = history !== null && total === 0
  const all = [...views, ...own]
  const open = zoomed ? undefined : all.find(view => sameFilters(view.filters, filters))
  const isOwn = open !== undefined && own.includes(open)
  const nameOf = ({ field, value }: Filter) => sides.find(one => one.field === field)?.name(value) ?? value

  const daily = columns.some(column => column.hours >= 24)
  const long = columns.length > 0 && columns.reduce((hours, column) => hours + column.hours, 0) > 48
  const label = (index: number, whole = false) => {
    const column = columns[index]
    if (!column) return ''
    const { day, time } = clockOf(column.at, locale)
    return daily ? day : long || whole ? `${day} ${time}` : time
  }
  const step = Math.max(1, Math.ceil(columns.length / 5))

  const columnAt = (event: PointerEvent<HTMLElement>) => {
    const box = event.currentTarget.getBoundingClientRect()
    const place = Math.floor((event.clientX - box.left) / box.width * columns.length)
    return Math.max(0, Math.min(place, columns.length - 1))
  }
  const closer = (first: number, last: number) => {
    const next = spanOf(columns, span, first, last)
    setAt(null)
    setFrom(null)
    // One hour has nothing inside it to look at.
    if (next.hours > 1 && next.hours < span.hours) onZoom(next)
  }
  const keys = (event: KeyboardEvent) => {
    const last = columns.length - 1
    const now = at ?? last
    const to = { ArrowLeft: now - 1, ArrowRight: now + 1, Home: 0, End: last }[event.key]
    if (to !== undefined) setAt(Math.max(0, Math.min(to, last)))
    else if (event.key === 'Enter') closer(now, now)
    else if (event.key === 'Escape' && zoomed) onZoom(null)
    else return
    event.preventDefault()
  }

  const chosen = (index: number) => from === null || at === null
    ? index === at
    : index >= Math.min(from, at) && index <= Math.max(from, at)

  return (
    <section className="ds-card ds-card--flush" aria-label={title}>
      <div className="ds-explore__bar">
        {all.map((view, index) => (
          <button key={`${index}-${view.name}`} type="button" className="ds-chip" aria-pressed={view === open}
            onClick={() => { onFilters(view.filters); onZoom(null) }}>
            <bdi>{view.name}</bdi>
          </button>
        ))}
        {isOwn && (
          <Button variant="ghost" size="sm" leadingIcon={<Trash2 className="size-4" aria-hidden="true" />}
            onClick={() => { setOwn(own.filter(view => view !== open)); onFilters([]) }}>
            {t('xwhmSecurity.protection.deleteView')}
          </Button>
        )}
        {!open && filters.map(filter => (
          <button key={`${filter.field}${filter.value}${filter.not}`} type="button" className="ds-chip ds-chip--filter"
            aria-label={t('xwhmSecurity.protection.removeFilter', { name: nameOf(filter) })}
            onClick={() => onFilters(filters.filter(one => one !== filter))}>
            <bdi>{filter.not ? t('xwhmSecurity.protection.without', { name: nameOf(filter) }) : nameOf(filter)}</bdi>
            <X className="size-4" aria-hidden="true" />
          </button>
        ))}
        {zoomed && columns.length > 0 && (
          <button type="button" className="ds-chip ds-chip--filter" onClick={() => onZoom(null)}
            aria-label={t('xwhmSecurity.protection.wholeTime')}>
            <bdi dir="ltr">{label(0, true)} – {label(columns.length - 1, true)}</bdi>
            <X className="size-4" aria-hidden="true" />
          </button>
        )}
        {!open && filters.length > 0 && own.length < VIEWS_KEPT && (
          <Button variant="ghost" size="sm" leadingIcon={<Plus className="size-4" aria-hidden="true" />}
            onClick={() => setNaming(filters.map(nameOf).join(' · ').slice(0, 40))}>
            {t('xwhmSecurity.protection.saveView')}
          </Button>
        )}
      </div>

      <div className="ds-explore__body" data-quiet={quiet || undefined}>
        <div className="ds-explore__chart">
          <p className="ds-explore__head" id={chart}>
            <b>{history ? formatNum(total) : '—'}</b>
            <span>
              {title}
              {before !== null && !zoomed && ` · ${t('xwhmSecurity.protection.periodBefore', { count: formatNum(before) })}`}
            </span>
            {parts.length > 1 && parts.map(part => (
              <span key={part.id} className="ds-explore__key"><i data-quiet={part.quiet || undefined} />{part.label}</span>
            ))}
          </p>
          {quiet && (
            <p className="ds-explore__none">
              {filters.length ? t('xwhmSecurity.protection.nothingMatches') : t('xwhmSecurity.protection.nothingYet')}
            </p>
          )}
          {!quiet && <>
            <div className="ds-explore__scale" aria-hidden="true">
              <span>{formatNum(end)}</span><span>{formatNum(end / 2)}</span><span>0</span>
            </div>
            <div className="ds-explore__plot" dir="ltr" tabIndex={0} role="slider" aria-labelledby={chart}
              aria-valuemin={0} aria-valuemax={Math.max(0, columns.length - 1)} aria-valuenow={at ?? Math.max(0, columns.length - 1)}
              aria-valuetext={columns.length ? `${label(at ?? columns.length - 1, true)}: ${formatNum(sums[at ?? columns.length - 1] ?? 0)}` : ''}
              onKeyDown={keys} onBlur={() => { setAt(null); setFrom(null) }}
              onPointerMove={event => setAt(columnAt(event))}
              onPointerLeave={() => { if (from === null) setAt(null) }}
              onPointerDown={event => {
                if (event.button !== 0 || !columns.length) return
                if (event.pointerType === 'mouse') event.currentTarget.setPointerCapture(event.pointerId)
                setFrom(columnAt(event))
              }}
              onPointerUp={event => { if (from !== null) closer(from, columnAt(event)) }}
              onPointerCancel={() => setFrom(null)}>
              {columns.map((column, index) => (
                <span key={column.at} className="ds-explore__column" data-on={chosen(index) || undefined}>
                  <svg aria-hidden="true">
                    {/* Each part goes on down behind the ones under it, so only its top is round. */}
                    {partsOf(index).filter(part => part.hits > 0).map((part, place, shown) => (
                      <rect key={part.id} data-quiet={part.quiet || undefined} width="100%" height="100%" rx="4"
                        y={`${100 - shown.slice(0, place + 1).reduce((all, one) => all + one.hits, 0) / end * 100}%`} />
                    )).toReversed()}
                  </svg>
                  {index === at && (
                    <span className="ds-explore__tip" aria-hidden="true" data-side={index < columns.length / 3 ? 'start' : index >= columns.length * 2 / 3 ? 'end' : undefined}>
                      <span>{label(at, true)}{daily ? '' : ' UTC'}</span>
                      {parts.length > 1
                        ? partsOf(at).map(part => <span key={part.id} dir="auto">{part.label} <b>{formatNum(part.hits)}</b></span>)
                        : <b>{formatNum(sums[at] ?? 0)}</b>}
                    </span>
                  )}
                </span>
              ))}
            </div>
            <div className="ds-explore__times" dir="ltr" aria-hidden="true">
              {columns.map((column, index) => (
                <span key={column.at}>
                  {index % step === 0 && index <= columns.length - step / 2 && (
                    <span>{long && !zoomed ? clockOf(column.at, locale).day : label(index)}</span>
                  )}
                </span>
              ))}
            </div>
          </>}
        </div>

        {!quiet && (
          <div className="ds-explore__side">
            <div className="ds-explore__sides" role="group" aria-label={t('xwhmSecurity.protection.groupBy')}>
              {sides.map(one => (
                <button key={one.field} type="button" aria-pressed={one === side} onClick={() => setBy(one.field)}>{one.label}</button>
              ))}
            </div>
            {history && side && (side.values.length === 0
              ? <p className="px-4 pb-4 text-[14px] leading-(--ds-lh-14) text-text-2">{t('xwhmSecurity.protection.nothingYet')}</p>
              : <ul className="ds-explore__list">
                  {side.values.slice(0, 7).map(({ value, hits }) => {
                    const name = side.name(value)
                    const text: ReactNode = side.technical ? <Bdi>{name}</Bdi> : name
                    return (
                      <li key={value}>
                        <button type="button" className="ds-explore__value"
                          onClick={() => onFilters(withFilter(filters, { field: side.field, value, not: false }))}>
                          <span title={name}>{text}</span>
                          <b>{formatNum(hits)}</b>
                          <ShareBar percent={hits / most * 100} />
                        </button>
                        <button type="button" className="ds-explore__out" title={t('xwhmSecurity.protection.leaveOut')}
                          aria-label={t('xwhmSecurity.protection.leaveOutName', { name })}
                          onClick={() => onFilters(withFilter(filters, { field: side.field, value, not: true }))}>
                          <EyeOff className="size-4" aria-hidden="true" />
                        </button>
                      </li>
                    )
                  })}
                </ul>)}
          </div>
        )}
      </div>

      <SaveView name={naming} onClose={() => setNaming(null)}
        onSave={name => { setOwn([...own, { name, filters }]); setNaming(null) }} />
    </section>
  )
}

function SaveView({ name, onClose, onSave }: {
  readonly name: string | null
  readonly onClose: () => void
  readonly onSave: (name: string) => void
}) {
  const { t } = useSecurityText()
  const form = useId()
  return (
    <Dialog open={name !== null} onOpenChange={open => { if (!open) onClose() }}
      title={t('xwhmSecurity.protection.saveView')}
      description={t('xwhmSecurity.protection.viewsStayHere')}
      footer={<>
        <Button variant="secondary" onClick={onClose}>{t('common.cancel')}</Button>
        <Button variant="primary" type="submit" form={form}>{t('common.save')}</Button>
      </>}>
      <Form id={form} onSubmit={event => {
        event.preventDefault()
        const text = String(new FormData(event.currentTarget).get('name') ?? '').trim()
        if (text) onSave(text)
      }}>
        <Field label={t('xwhmSecurity.protection.viewName')} required>
          {({ id }) => <Input id={id} name="name" defaultValue={name ?? ''} maxLength={40} autoComplete="off" />}
        </Field>
      </Form>
    </Dialog>
  )
}
