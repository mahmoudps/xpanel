import { ArrowDown, ArrowUp, GripVertical } from 'lucide-react'
import { useEffect, useLayoutEffect, useRef, useState, type KeyboardEvent, type PointerEvent, type ReactNode } from 'react'
import { useI18n } from '../lib/i18n.tsx'

export interface SortableListProps<T> {
  /** Names the list for screen readers. */
  readonly label: string
  readonly items: readonly T[]
  readonly getId: (item: T) => string
  /** The item in words, for its handle and for what is said after a move. */
  readonly getLabel: (item: T) => string
  readonly renderItem: (item: T, place: number) => ReactNode
  /** The new order of all ids; the page keeps it and decides when it is saved. */
  readonly onOrder: (ids: readonly string[]) => void
  readonly disabled?: boolean
  readonly className?: string
}

/** The list with one of its ids at another place. */
export function moved(ids: readonly string[], id: string, to: number): readonly string[] {
  const rest = ids.filter(other => other !== id)
  rest.splice(Math.max(0, Math.min(to, rest.length)), 0, id)
  return rest
}

/** How close to the edge of the window a dragged row makes the page scroll. */
const EDGE = 72

/**
 * A list put in order by dragging a row at its handle, with the arrow keys on that handle, or with the two buttons of
 * the row for whoever cannot drag. Each move is said aloud.
 */
export function SortableList<T>({ label, items, getId, getLabel, renderItem, onOrder, disabled = false, className = '' }: SortableListProps<T>) {
  const { t } = useI18n()
  const list = useRef<HTMLOListElement>(null)
  const drag = useRef<{ readonly id: string; readonly grab: number; y: number; scrolls: boolean } | null>(null)
  const [held, setHeld] = useState<string | null>(null)
  const [said, setSaid] = useState('')
  // The order under the pointer stays in here until the row is let go, so nothing around the list moves meanwhile.
  const [draft, setDraft] = useState<readonly string[] | null>(null)
  const given = items.map(getId)
  const ids = draft?.length === given.length && draft.every(id => given.includes(id)) ? draft : given
  const rows = ids.map(id => items[given.indexOf(id)]!)

  const rowOf = (id: string) => list.current?.querySelector<HTMLElement>(`:scope > [data-row="${CSS.escape(id)}"]`) ?? null

  const say = (id: string, to: number) => {
    const item = items.find(row => getId(row) === id)
    if (item) setSaid(t('table.movedTo', { item: getLabel(item), place: to + 1, count: items.length }))
  }
  const move = (id: string, to: number) => {
    if (disabled || to < 0 || to >= ids.length || to === ids.indexOf(id)) return
    onOrder(moved(ids, id, to))
    say(id, to)
  }

  // The held row stays under the pointer while the others make room.
  const follow = () => {
    const now = drag.current
    const row = now && rowOf(now.id)
    if (!now || !row) return
    row.style.transform = ''
    row.style.transform = `translateY(${now.y - now.grab - row.getBoundingClientRect().top}px)`
  }
  useLayoutEffect(follow)

  const start = (event: PointerEvent<HTMLButtonElement>, id: string) => {
    const row = rowOf(id)
    if (disabled || event.button !== 0 || !row) return
    drag.current = { id, grab: event.clientY - row.getBoundingClientRect().top, y: event.clientY, scrolls: false }
    setHeld(id)
  }
  /** Gives the held row the place under the pointer. */
  const settle = () => {
    const now = drag.current
    if (!now) return
    const from = ids.indexOf(now.id)
    const middle = (id: string) => {
      const box = rowOf(id)?.getBoundingClientRect()
      return box ? box.top + box.height / 2 : 0
    }
    let to = from
    while (to > 0 && now.y < middle(ids[to - 1]!)) to -= 1
    while (to < ids.length - 1 && now.y > middle(ids[to + 1]!)) to += 1
    if (to !== from) setDraft(moved(ids, now.id, to))
    else follow()
  }
  const release = (keep: boolean) => {
    const now = drag.current
    if (!now) return
    drag.current = null
    const row = rowOf(now.id)
    if (row) row.style.transform = ''
    setHeld(null)
    setDraft(null)
    const to = ids.indexOf(now.id)
    if (!keep || to === given.indexOf(now.id)) return
    onOrder(ids)
    say(now.id, to)
  }
  const latest = useRef({ settle, release })
  useLayoutEffect(() => { latest.current = { settle, release } })
  // The window hears the pointer: a row that takes another place leaves the page for a moment, and would lose it.
  useEffect(() => {
    if (held === null) return
    // At the edge of the window the page goes on by itself, also under a pointer that stands still.
    const scroll = () => {
      const now = drag.current
      if (!now) return
      const by = now.y < EDGE ? -8 : now.y > window.innerHeight - EDGE ? 8 : 0
      now.scrolls = by !== 0
      if (by === 0) return
      window.scrollBy(0, by)
      latest.current.settle()
      requestAnimationFrame(scroll)
    }
    const over = (event: globalThis.PointerEvent) => {
      const now = drag.current
      if (!now) return
      now.y = event.clientY
      latest.current.settle()
      if (!now.scrolls) scroll()
    }
    const drop = () => latest.current.release(true)
    const cancel = () => latest.current.release(false)
    window.addEventListener('pointermove', over)
    window.addEventListener('pointerup', drop)
    window.addEventListener('pointercancel', cancel)
    return () => {
      window.removeEventListener('pointermove', over)
      window.removeEventListener('pointerup', drop)
      window.removeEventListener('pointercancel', cancel)
    }
  }, [held])
  const keys = (event: KeyboardEvent, id: string) => {
    if (event.key === 'Escape') return release(false)
    const at = ids.indexOf(id)
    const to = { ArrowUp: at - 1, ArrowDown: at + 1, Home: 0, End: ids.length - 1 }[event.key]
    if (to === undefined) return
    event.preventDefault()
    move(id, to)
  }

  return (
    <>
      <ol ref={list} aria-label={label} className={`ds-sort ${className}`.trim()}>
        {rows.map((item, place) => {
          const id = getId(item)
          return (
            <li key={id} data-row={id} data-held={held === id || undefined}>
              <button type="button" className="ds-sort__handle" disabled={disabled}
                aria-label={t('table.moveItem', { item: getLabel(item) })}
                onPointerDown={event => start(event, id)}
                onKeyDown={event => keys(event, id)}>
                <GripVertical className="size-4" aria-hidden="true" />
              </button>
              <div className="ds-sort__content">{renderItem(item, place)}</div>
              <span className="ds-sort__steps">
                <button type="button" disabled={disabled || place === 0} aria-label={t('table.moveUp', { item: getLabel(item) })}
                  onClick={() => move(id, place - 1)}>
                  <ArrowUp className="size-4" aria-hidden="true" />
                </button>
                <button type="button" disabled={disabled || place === ids.length - 1} aria-label={t('table.moveDown', { item: getLabel(item) })}
                  onClick={() => move(id, place + 1)}>
                  <ArrowDown className="size-4" aria-hidden="true" />
                </button>
              </span>
            </li>
          )
        })}
      </ol>
      <p role="status" className="sr-only">{said}</p>
    </>
  )
}
