import { AlertCircle, AlertTriangle, CheckCircle2, Info, X } from 'lucide-react'
import { createContext, useCallback, useContext, useEffect, useId, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from 'react'
import { createPortal } from 'react-dom'
import { useLocation } from 'react-router'
import { onChangeSent, onHostWarnings } from '../lib/api-client.ts'
import { splitCommand } from '../lib/commands.ts'
import { hostWarningToast } from '../lib/host-warnings.ts'
import { useI18n } from '../lib/i18n.tsx'
import { Button } from './Button.tsx'
import { CodeBlock } from './CodeBlock.tsx'

export type ToastTone = 'ok' | 'warn' | 'bad' | 'info'

export interface ToastInput {
  readonly title: string
  readonly description?: string
  readonly tone?: ToastTone
  readonly durationMs?: number
  readonly onUndo?: () => void | Promise<void>
  readonly undoLabel?: string
}

interface ToastEntry extends ToastInput {
  readonly id: string
  readonly tone: ToastTone
  /** When it appeared, on the clock of `Event.timeStamp`. */
  readonly at: number
}

interface ToastContextValue {
  readonly pushToast: (toast: ToastInput) => string
  readonly dismissToast: (id: string) => void
  /** Drops the errors the person has acted after: the next submit, page or result makes them old. */
  readonly clearAnswered: () => void
}

const ToastContext = createContext<ToastContextValue | null>(null)

/** Shows the toasts inside an open dialog or drawer until the returned function runs. */
export const ToastOutletContext = createContext<(outlet: HTMLElement) => () => void>(() => () => undefined)

/** The toasts left once `answeredAt` passed: errors older than it are gone, a result nobody acted on yet stays. */
export function unanswered<T extends { readonly tone: ToastTone; readonly at: number }>(items: readonly T[], answeredAt: number): readonly T[] {
  return items.some(item => old(item, answeredAt)) ? items.filter(item => !old(item, answeredAt)) : items
}

function old(item: { readonly tone: ToastTone; readonly at: number }, answeredAt: number): boolean {
  return (item.tone === 'bad' || item.tone === 'warn') && item.at < answeredAt
}

const tones = {
  ok: { icon: CheckCircle2, color: 'text-ok', border: 'border-ok-line' },
  warn: { icon: AlertTriangle, color: 'text-warn', border: 'border-warn-line' },
  bad: { icon: AlertCircle, color: 'text-bad', border: 'border-bad-line' },
  info: { icon: Info, color: 'text-info', border: 'border-info-line' },
}

function Toast({ item, dismiss }: { item: ToastEntry; dismiss: (id: string) => void }) {
  const { t } = useI18n()
  const titleId = useId()
  const [hovering, setHovering] = useState(false)
  const [focused, setFocused] = useState(false)
  const [undo, setUndo] = useState<'idle' | 'pending' | 'unconfirmed'>('idle')
  const origin = useRef<HTMLElement | null>(null)
  const closeButton = useRef<HTMLButtonElement>(null)
  const failed = undo === 'unconfirmed'
  const pending = undo === 'pending'
  const tone = failed ? 'bad' : item.tone
  const { icon: Icon, border, color } = tones[tone]
  const { text, command } = splitCommand(item.description ?? '')

  useEffect(() => {
    if (hovering || focused || undo !== 'idle') return
    // A message that gives a command stays until its reader closes it.
    const stays = item.tone === 'bad' || command
    const duration = item.durationMs ?? (item.onUndo ? 7000 : stays ? 0 : 4500)
    if (duration <= 0) return
    const timer = window.setTimeout(() => dismiss(item.id), duration)
    return () => window.clearTimeout(timer)
  }, [item, command, dismiss, hovering, focused, undo])

  const close = () => {
    const current = document.activeElement
    if ((current === document.body || closeButton.current?.parentElement?.contains(current)) && origin.current?.isConnected) {
      origin.current.focus({ preventScroll: true })
    }
    dismiss(item.id)
  }

  const restore = async () => {
    if (!item.onUndo || undo !== 'idle') return
    setUndo('pending')
    try {
      await item.onUndo()
      close()
    } catch {
      // An interrupted undo may already have changed server state. Never replay it.
      setUndo('unconfirmed')
      if (document.activeElement === document.body) closeButton.current?.focus()
    }
  }

  return (
    <div
      data-toast=""
      className={`pointer-events-auto shrink-0 rounded-card border p-4 shadow-[var(--shadow)] bg-surface flex flex-wrap items-start gap-3 wrap-anywhere ${border}`}
      onMouseEnter={() => setHovering(true)}
      onMouseLeave={() => setHovering(false)}
      onFocus={event => {
        if (event.relatedTarget instanceof HTMLElement && !event.currentTarget.contains(event.relatedTarget)) {
          origin.current = event.relatedTarget
        }
        setFocused(true)
      }}
      onBlur={event => {
        if (!event.currentTarget.contains(event.relatedTarget)) setFocused(false)
      }}
      onKeyDown={event => {
        if (event.key === 'Escape' && !pending) {
          event.stopPropagation()
          close()
        }
      }}
    >
      <Icon className={`size-5 shrink-0 ${color}`} aria-hidden="true" />
      <div className="min-w-0 flex-1">
        <div className="space-y-1" role={tone === 'bad' ? 'alert' : 'status'}>
          <p id={titleId} className="text-[14px] leading-(--ds-lh-14) font-semibold text-text">
            {failed ? t('states.undoUnconfirmed') : item.title}
          </p>
          {(failed || item.description) && (
            <div className="text-[13px] leading-(--ds-lh-13) text-text-2">
              {failed ? t('states.unknownOutcomeBody') : text}
            </div>
          )}
        </div>
        {item.onUndo && !failed && (
          <Button className="mt-2" size="sm" loading={pending} aria-describedby={titleId} onClick={() => void restore()}>
            {item.undoLabel ?? t('common.undo')}
          </Button>
        )}
      </div>
      <Button ref={closeButton} variant="ghost" size="sm" iconOnly className="shrink-0"
        disabled={pending} onClick={close} aria-label={t('common.close')} aria-describedby={titleId}>
        <X className="size-4" aria-hidden="true" />
      </Button>
      {command && !failed && <div className="basis-full"><CodeBlock code={command} /></div>}
    </div>
  )
}

/** Scrolls `control` out from under the toasts, with room below the page when it has none left. */
function uncover(control: Element | null, region: HTMLElement | null): void {
  if (!control?.isConnected || !region?.firstElementChild || region.contains(control)) return
  const under = control.getBoundingClientRect()
  const over = region.getBoundingClientRect()
  if (under.right <= over.left || under.left >= over.right || under.bottom <= over.top || under.top >= over.bottom) return
  document.body.style.paddingBlockEnd = `${Math.ceil(over.height) + 24}px`
  window.scrollBy({ top: under.bottom - over.top + 8 })
}

export function ToastProvider({ children }: { readonly children: ReactNode }) {
  const { locale } = useI18n()
  const [items, setItems] = useState<readonly ToastEntry[]>([])
  const [outlets, setOutlets] = useState<readonly { readonly node: HTMLElement; readonly since: number }[]>([])
  // An open panel shows its own results; what the page said before it opened stays on the page under it.
  const outlet = outlets.at(-1)
  const ofPanel = outlet ? items.filter(item => item.at >= outlet.since) : []
  const ofPage = outlet ? items.filter(item => item.at < outlet.since) : items
  const region = useRef<HTMLDivElement>(null)
  const sequence = useRef(0)
  /** The last press, submit or browser navigation, and the control pressed. */
  const act = useRef<{ readonly at: number; readonly control: Element | null }>({ at: 0, control: null })

  const clearAnswered = useCallback(() => setItems(prev => unanswered(prev, act.current.at)), [])
  const dismissToast = useCallback((id: string) => {
    setItems(prev => prev.filter(item => item.id !== id))
  }, [])
  const pushToast = useCallback((toast: ToastInput): string => {
    const entry: ToastEntry = { ...toast, id: `toast-${++sequence.current}`, tone: toast.tone ?? 'info', at: performance.now() }
    setItems(prev => [entry, ...unanswered(prev, act.current.at).filter(item => item.title !== entry.title).slice(0, 4)])
    return entry.id
  }, [])
  const showIn = useCallback((node: HTMLElement) => {
    setOutlets(prev => [...prev, { node, since: performance.now() }])
    return () => {
      setOutlets(prev => prev.filter(item => item.node !== node))
      clearAnswered()
    }
  }, [clearAnswered])

  useEffect(() => onChangeSent(clearAnswered), [clearAnswered])
  // One place for every page: whatever was changed, what the server left out of it is said.
  useEffect(() => onHostWarnings(warnings => { pushToast(hostWarningToast(warnings, locale)) }), [locale, pushToast])
  useEffect(() => {
    const record = (event: Event) => {
      if (event instanceof KeyboardEvent && event.key !== 'Enter') return
      const target = event.target instanceof Element ? event.target : null
      if (target?.closest('[data-toast]')) return
      act.current = { at: event.timeStamp, control: target?.closest('button, a, input, select, textarea') ?? null }
    }
    const events = ['click', 'keydown', 'popstate'] as const
    for (const name of events) window.addEventListener(name, record, true)
    return () => { for (const name of events) window.removeEventListener(name, record, true) }
  }, [])
  // The page shows its toasts over its own corner, so the control in use never stays under them.
  useLayoutEffect(() => {
    if (!items.length) return
    if (outlet) {
      // The toasts just took room beside the panel's buttons: the newest comes into view, and the pressed button stays in it.
      if (outlet.node.parentElement?.contains(act.current.control)) {
        outlet.node.querySelector('[data-toast]')?.scrollIntoView({ block: 'nearest' })
        act.current.control?.scrollIntoView({ block: 'nearest' })
      }
      return
    }
    uncover(act.current.control, region.current)
    // Only for the keyboard: a page that moves between the press and the release of a pointer loses the click.
    const focused = ({ target }: FocusEvent) => {
      if (target instanceof Element && target.matches(':focus-visible')) uncover(target, region.current)
    }
    document.addEventListener('focusin', focused)
    return () => {
      document.removeEventListener('focusin', focused)
      document.body.style.removeProperty('padding-block-end')
    }
  }, [items, outlet])

  const value = useMemo<ToastContextValue>(() => ({ pushToast, dismissToast, clearAnswered }), [pushToast, dismissToast, clearAnswered])
  const list = (entries: readonly ToastEntry[]) => entries.map(item => <Toast key={item.id} item={item} dismiss={dismissToast} />)
  return (
    <ToastContext.Provider value={value}>
      <ToastOutletContext value={showIn}>{children}</ToastOutletContext>
      <div
        ref={region}
        aria-live="polite"
        className={`fixed inset-be-3 inset-e-3 ${outlet ? 'z-[70]' : 'z-[100]'} flex flex-col gap-2 max-h-[50dvh] overflow-y-auto p-1 max-w-sm w-[calc(100vw-24px)] pointer-events-none`}
      >
        {list(ofPage)}
      </div>
      {outlet && createPortal(
        <div aria-live="polite" className={`flex flex-col gap-2 ${ofPanel.length ? 'mt-4' : ''}`.trim()}>{list(ofPanel)}</div>,
        outlet.node,
      )}
    </ToastContext.Provider>
  )
}

export function useToast(): Pick<ToastContextValue, 'pushToast' | 'dismissToast'> {
  return useToastContext()
}

/** Leaves the errors of the page behind when another page opens. */
export function useClearToastsOnNavigation(): void {
  const { pathname } = useLocation()
  const { clearAnswered } = useToastContext()
  useEffect(clearAnswered, [pathname, clearAnswered])
}

function useToastContext(): ToastContextValue {
  const ctx = useContext(ToastContext)
  if (!ctx) {
    throw new Error('useToast must be used within a ToastProvider')
  }
  return ctx
}
