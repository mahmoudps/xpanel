import * as RadixTabs from '@radix-ui/react-tabs'
import type { ReactNode } from 'react'
import { useI18n } from '../lib/i18n.tsx'

export interface TabItem {
  readonly value: string
  readonly label: string
  readonly content: ReactNode
  readonly disabled?: boolean
}

export interface TabsProps {
  readonly items: readonly TabItem[]
  readonly value?: string
  readonly defaultValue?: string
  readonly onValueChange?: (value: string) => void
  readonly className?: string
}

export function Tabs({ items, value, defaultValue, onValueChange, className = '' }: TabsProps) {
  const { dir } = useI18n()
  const fallback = defaultValue ?? items[0]?.value ?? ''

  return (
    <RadixTabs.Root
      value={value}
      defaultValue={value === undefined ? fallback : undefined}
      onValueChange={onValueChange}
      dir={dir}
      className={className}
    >
      <RadixTabs.List
        className="flex flex-wrap items-center gap-1 border-b border-line mb-4"
        onFocus={event => {
          // The list is a tab stop only to reach the tabs: hand its focus to the active tab.
          if (event.target === event.currentTarget) {
            event.currentTarget.querySelector<HTMLElement>('[role="tab"][data-state="active"]')?.focus()
          }
        }}
      >
        {items.map(item => (
          <RadixTabs.Trigger
            key={item.value}
            value={item.value}
            disabled={item.disabled}
            className="min-h-[44px] px-4 py-2 text-[14px] leading-[22px] font-medium text-muted border-b-2 border-transparent hover:text-text data-[state=active]:text-accent data-[state=active]:border-accent data-[state=active]:font-semibold cursor-pointer disabled:opacity-50 disabled:cursor-not-allowed"
          >
            {item.label}
          </RadixTabs.Trigger>
        ))}
      </RadixTabs.List>
      {items.map(item => (
        <RadixTabs.Content key={item.value} value={item.value} className="outline-none">
          {item.content}
        </RadixTabs.Content>
      ))}
    </RadixTabs.Root>
  )
}
