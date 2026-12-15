import { AlertCircle, CheckCircle2, Info, X } from 'lucide-react'
import { createContext, useCallback, useContext, useMemo, useRef, useState, type ReactNode } from 'react'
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

export function ToastProvider({ children }: { readonly children: ReactNode }) {
  const { t } = useI18n()
  const [items, setItems] = useState<readonly ToastEntry[]>([])
  const timers = useRef<Map<string, number>>(new Map())

  const dismissToast = useCallback((id: string) => {
    const timer = timers.current.get(id)
    if (timer !== undefined) {
      window.clearTimeout(timer)
      timers.current.delete(id)
    }
    setItems(prev => prev.filter(item => item.id !== id))
  }, [])

  const pushToast = useCallback((toast: ToastInput): string => {
    const id = `toast-${Date.now()}-${Math.random().toString(36).slice(2, 8)}`
    const entry: ToastEntry = {
      ...toast,
      id,
      tone: toast.tone ?? 'info',
    }
    setItems(prev => [...prev.slice(-4), entry])
    const duration = toast.durationMs ?? (toast.onUndo ? 7000 : 4500)
    if (duration > 0) {
      const timer = window.setTimeout(() => dismissToast(id), duration)
      timers.current.set(id, timer)
    }
    return id
  }, [dismissToast])

  const value = useMemo<ToastContextValue>(() => ({ pushToast, dismissToast }), [pushToast, dismissToast])

  return (
    <ToastContext.Provider value={value}>
      {children}
      <div
        aria-live="polite"
        className="fixed inset-be-4 inset-e-4 z-[100] flex flex-col gap-2 max-w-sm w-[calc(100vw-32px)] pointer-events-none"
      >
        {items.map(item => (
          <div
            key={item.id}
            role={item.tone === 'bad' ? 'alert' : 'status'}
            className={`pointer-events-auto rounded-card border p-4 shadow-[var(--shadow)] bg-surface flex items-start gap-3 ${
              item.tone === 'ok'
                ? 'border-ok-line'
                : item.tone === 'warn'
                  ? 'border-warn-line'
                  : item.tone === 'bad'
                    ? 'border-bad-line'
                    : 'border-line'
            }`}
          >
            <span
              className={`mt-0.5 shrink-0 ${
                item.tone === 'ok'
                  ? 'text-ok'
                  : item.tone === 'warn'
                    ? 'text-warn'
                    : item.tone === 'bad'
                      ? 'text-bad'
                      : 'text-info'
              }`}
              aria-hidden="true"
            >
              {item.tone === 'ok' ? (
                <CheckCircle2 className="size-4" />
              ) : item.tone === 'bad' || item.tone === 'warn' ? (
                <AlertCircle className="size-4" />
              ) : (
                <Info className="size-4" />
              )}
            </span>
            <div className="min-w-0 flex-1">
              <p className="m-0 text-[14px] leading-[22px] font-semibold text-text">{item.title}</p>
              {item.description && (
                <p className="mt-0.5 mb-0 text-[13px] leading-[20px] text-text-2">{item.description}</p>
              )}
              {item.onUndo && (
                <div className="mt-2">
                  <Button
                    variant="secondary"
                    size="sm"
                    onClick={() => {
                      void item.onUndo?.()
                      dismissToast(item.id)
                    }}
                  >
                    {item.undoLabel ?? t('common.undo')}
                  </Button>
                </div>
              )}
            </div>
            <button
              type="button"
              onClick={() => dismissToast(item.id)}
              aria-label={t('common.close')}
              className="ds-btn ds-btn--ghost ds-btn--sm ds-btn--icon shrink-0"
            >
              <X className="size-4" aria-hidden="true" />
            </button>
          </div>
        ))}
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
