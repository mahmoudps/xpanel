import * as DialogPrimitive from '@radix-ui/react-dialog'
import { X } from 'lucide-react'
import { useContext, useLayoutEffect, useRef, useState, type ReactNode } from 'react'
import { useI18n } from '../lib/i18n.tsx'
import { ActionTitleContext } from './ErrorState.tsx'
import { FormScope, useForm, type FormHandle } from './Form.tsx'
import { ToastOutletContext } from './Toast.tsx'

export interface DialogProps {
  readonly open: boolean
  readonly onOpenChange: (open: boolean) => void
  readonly title: string
  readonly description?: ReactNode
  readonly busy?: boolean
  /** The form this panel holds, for a page that puts the server's field errors on its fields. */
  readonly form?: FormHandle
  readonly children: ReactNode
  readonly footer?: ReactNode
}

export function Dialog(props: DialogProps) {
  return <DialogPanel {...props} drawer={false} />
}

// Most panel dialogs are controlled by an external button, including actions in row menus.
// Radix can return focus to its own Trigger only, so remember that external origin here.
export function DialogPanel({
  open, onOpenChange, title, description, children, footer, busy = false, form: ownForm, drawer,
}: DialogProps & { readonly drawer: boolean }) {
  const { t } = useI18n()
  const origin = useRef<HTMLElement | null>(null)
  const innerForm = useForm()
  const form = ownForm ?? innerForm
  // Results show inside the open panel: reachable by keyboard, no outside click, and never over its buttons.
  const showToastsIn = useContext(ToastOutletContext)
  const [outlet, setOutlet] = useState<HTMLElement | null>(null)
  useLayoutEffect(() => (open && outlet ? showToastsIn(outlet) : undefined), [open, outlet, showToastsIn])

  return (
    <DialogPrimitive.Root open={open} onOpenChange={next => { if (!busy) onOpenChange(next) }}>
      <DialogPrimitive.Portal>
        <DialogPrimitive.Overlay className="ds-overlay" />
        <DialogPrimitive.Content
          className={drawer ? 'ds-drawer flex flex-col overscroll-contain' : 'ds-dialog overscroll-contain'}
          aria-modal="true"
          aria-busy={busy || undefined}
          {...(!description && { 'aria-describedby': undefined })}
          onEscapeKeyDown={event => {
            // An open suggestion list or a focused toast closes and a shown password hides first; each handles the key itself.
            if (document.activeElement?.matches('input[role="combobox"][aria-expanded="true"], [data-revealed] *, [data-toast] *')) event.preventDefault()
          }}
          onOpenAutoFocus={event => {
            const active = document.activeElement
            const menuTrigger = active?.closest('[role="menu"]')?.getAttribute('aria-labelledby')
            origin.current = menuTrigger ? document.getElementById(menuTrigger)
              : active instanceof HTMLElement && active !== document.body ? active : null
            const initial = event.target instanceof HTMLElement
              ? event.target.querySelector<HTMLElement>('[data-dialog-initial]:enabled')
              : null
            if (initial) {
              event.preventDefault()
              initial.focus()
            }
          }}
          onCloseAutoFocus={event => {
            event.preventDefault()
            // Never steal focus from a new route or another dialog.
            if (document.activeElement !== document.body) return
            const target = origin.current
            if (target?.isConnected && target.getClientRects().length && !target.matches(':disabled')) {
              target.focus({ preventScroll: true })
            } else {
              document.getElementById('main-content')?.focus({ preventScroll: true })
            }
          }}
        >
          <div className="flex shrink-0 items-start gap-4 pb-4 border-b border-line">
            <div className="min-w-0 flex-1 wrap-anywhere">
              <DialogPrimitive.Title className="text-[20px] leading-(--ds-lh-20) font-semibold text-text text-balance">
                {title}
              </DialogPrimitive.Title>
              {description && (
                <DialogPrimitive.Description asChild>
                  <div className="mt-2 text-[13px] leading-(--ds-lh-13) text-text-2 text-pretty">{description}</div>
                </DialogPrimitive.Description>
              )}
            </div>
            <DialogPrimitive.Close asChild>
              <button
                type="button"
                disabled={busy}
                aria-label={t('common.close')}
                className="ds-btn ds-btn--ghost ds-btn--sm ds-btn--icon shrink-0"
              >
                <X className="size-4" aria-hidden="true" />
              </button>
            </DialogPrimitive.Close>
          </div>
          <div className={`min-w-0 wrap-anywhere pt-4 ${drawer ? 'flex-1' : ''}`.trim()}>
            <ActionTitleContext value={title}>
              <FormScope form={form}>{children}</FormScope>
            </ActionTitleContext>
          </div>
          <div ref={setOutlet} className="shrink-0" />
          {footer && (
            <div
              className="mt-6 pt-4 border-t border-line flex shrink-0 flex-wrap items-center justify-end gap-3 wrap-anywhere"
              onClickCapture={event => {
                // The primary button submits the panel's form, so a wrong field stops it here.
                if ((event.target as Element).closest('.ds-btn--primary') && !form.check()) {
                  event.preventDefault()
                  event.stopPropagation()
                }
              }}
            >
              {footer}
            </div>
          )}
        </DialogPrimitive.Content>
      </DialogPrimitive.Portal>
    </DialogPrimitive.Root>
  )
}
