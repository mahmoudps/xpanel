import { AlertCircle, AlertTriangle, CheckCircle2, Info, X } from 'lucide-react'
import { createContext, useCallback, useContext, useEffect, useId, useMemo, useRef, useState, type ReactNode } from 'react'
import { useI18n } from '../lib/i18n.tsx'
import { Button } from './Button.tsx'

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
}

interface ToastContextValue {
  readonly pushToast: (toast: ToastInput) => string
  readonly dismissToast: (id: string) => void
}

const ToastContext = createContext<ToastContextValue | null>(null)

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

  useEffect(() => {
    if (hovering || focused || undo !== 'idle') return
    const duration = item.durationMs ?? (item.onUndo ? 7000 : item.tone === 'bad' ? 0 : 4500)
    if (duration <= 0) return
    const timer = window.setTimeout(() => dismiss(item.id), duration)
    return () => window.clearTimeout(timer)
  }, [item, dismiss, hovering, focused, undo])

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
      className={`pointer-events-auto shrink-0 rounded-card border p-4 shadow-[var(--shadow)] bg-surface flex items-start gap-3 wrap-anywhere ${border}`}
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
            <p className="text-[13px] leading-(--ds-lh-13) text-text-2">
              {failed ? t('states.unknownOutcomeBody') : item.description}
            </p>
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
    </div>
  )
}

export function ToastProvider({ children }: { readonly children: ReactNode }) {
  const [items, setItems] = useState<readonly ToastEntry[]>([])
  const sequence = useRef(0)
  const dismissToast = useCallback((id: string) => {
    setItems(prev => prev.filter(item => item.id !== id))
  }, [])
  const pushToast = useCallback((toast: ToastInput): string => {
    const entry: ToastEntry = { ...toast, id: `toast-${++sequence.current}`, tone: toast.tone ?? 'info' }
    setItems(prev => [entry, ...prev.slice(0, 4)])
    return entry.id
  }, [])

  const value = useMemo<ToastContextValue>(() => ({ pushToast, dismissToast }), [pushToast, dismissToast])
  return (
    <ToastContext.Provider value={value}>
      {children}
      <div
        aria-live="polite"
        className="fixed inset-be-3 inset-e-3 z-[100] flex flex-col gap-2 max-h-[50dvh] overflow-y-auto p-1 max-w-sm w-[calc(100vw-24px)] pointer-events-none"
      >
        {items.map(item => <Toast key={item.id} item={item} dismiss={dismissToast} />)}
      </div>
    </ToastContext.Provider>
  )
}

export function useToast(): ToastContextValue {
  const ctx = useContext(ToastContext)
  if (!ctx) {
    throw new Error('useToast must be used within a ToastProvider')
  }
  return ctx
}
