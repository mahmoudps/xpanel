import * as DialogPrimitive from '@radix-ui/react-dialog'
import { X } from 'lucide-react'
import type { ReactNode } from 'react'
import { useI18n } from '../lib/i18n.tsx'

export interface DrawerProps {
  readonly open: boolean
  readonly onOpenChange: (open: boolean) => void
  readonly title: string
  readonly description?: string
  readonly children: ReactNode
  readonly footer?: ReactNode
}

export function Drawer({ open, onOpenChange, title, description, children, footer }: DrawerProps) {
  const { t } = useI18n()

  return (
    <DialogPrimitive.Root open={open} onOpenChange={onOpenChange}>
      <DialogPrimitive.Portal>
        <DialogPrimitive.Overlay className="ds-overlay" />
        <DialogPrimitive.Content className="ds-drawer flex flex-col">
          <div className="flex items-start justify-between gap-4 pb-4 border-b border-line">
            <div className="min-w-0 flex-1">
              <DialogPrimitive.Title className="m-0 text-[20px] leading-[26px] font-semibold text-text">
                {title}
              </DialogPrimitive.Title>
              {description && (
                <DialogPrimitive.Description className="mt-1 mb-0 text-[13px] leading-[20px] text-muted">
                  {description}
                </DialogPrimitive.Description>
              )}
            </div>
            <DialogPrimitive.Close asChild>
              <button
                type="button"
                aria-label={t('common.close')}
                className="ds-btn ds-btn--ghost ds-btn--sm ds-btn--icon shrink-0"
              >
                <X className="size-4" aria-hidden="true" />
              </button>
            </DialogPrimitive.Close>
          </div>
          <div className="flex-1 overflow-y-auto pt-4">{children}</div>
          {footer && (
            <div className="mt-6 pt-4 border-t border-line flex flex-wrap items-center justify-end gap-3">
              {footer}
            </div>
          )}
        </DialogPrimitive.Content>
      </DialogPrimitive.Portal>
    </DialogPrimitive.Root>
  )
}
