import * as DropdownMenu from '@radix-ui/react-dropdown-menu'
import { MoreHorizontal } from 'lucide-react'
import type { ReactNode } from 'react'
import { useI18n } from '../lib/i18n.tsx'
import { Button } from './Button.tsx'

export interface ActionMenuItem {
  readonly id: string
  readonly label: string
  readonly icon?: ReactNode
  readonly destructive?: boolean
  readonly disabled?: boolean
  readonly onSelect: () => void
}

export interface ActionMenuProps {
  readonly items: readonly ActionMenuItem[]
  readonly label?: string
  readonly trigger?: ReactNode
  readonly align?: 'start' | 'center' | 'end'
}

export function ActionMenu({ items, label, trigger, align = 'end' }: ActionMenuProps) {
  const { dir, t } = useI18n()
  if (items.length === 0) return null

  return (
    <DropdownMenu.Root dir={dir}>
      <DropdownMenu.Trigger asChild>
        {trigger ?? (
          <Button
            variant="secondary"
            size="sm"
            iconOnly
            aria-label={label ?? t('common.moreActions')}
          >
            <MoreHorizontal className="size-4" aria-hidden="true" />
          </Button>
        )}
      </DropdownMenu.Trigger>
      <DropdownMenu.Portal>
        <DropdownMenu.Content
          align={align}
          sideOffset={4}
          collisionPadding={8}
          className="z-[110] min-w-48 max-w-(--radix-dropdown-menu-content-available-width) max-h-(--radix-dropdown-menu-content-available-height) overflow-y-auto overscroll-contain rounded-card border border-line bg-surface p-1 shadow-[var(--shadow)]"
        >
          {items.map(item => (
            <DropdownMenu.Item
              key={item.id}
              disabled={item.disabled}
              onSelect={item.onSelect}
              className={`flex min-h-11 sm:min-h-9 items-center gap-2 rounded-control px-3 py-2 text-start text-[14px] leading-(--ds-lh-14) cursor-pointer select-none data-[highlighted]:ring-2 data-[highlighted]:ring-inset data-[highlighted]:ring-focus data-[disabled]:text-muted data-[disabled]:cursor-not-allowed ${
                item.destructive
                  ? 'text-bad data-[highlighted]:bg-bad-soft'
                  : 'text-text data-[highlighted]:bg-accent-soft'
              }`}
            >
              {item.icon && <span className="shrink-0" aria-hidden="true">{item.icon}</span>}
              <span className="min-w-0 wrap-anywhere">{item.label}</span>
            </DropdownMenu.Item>
          ))}
        </DropdownMenu.Content>
      </DropdownMenu.Portal>
    </DropdownMenu.Root>
  )
}
