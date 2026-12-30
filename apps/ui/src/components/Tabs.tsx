import * as RadixTabs from '@radix-ui/react-tabs'
import type { ReactNode } from 'react'
import { useI18n } from '../lib/i18n.tsx'
import { RenderErrorBoundary } from './RenderErrorBoundary.tsx'

export interface TabItem {
  readonly value: string
  readonly label: string
  readonly content: ReactNode
  readonly disabled?: boolean
  /** The content stays while another tab is open, so nothing typed there is lost. */
  readonly keep?: boolean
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
  const fallback = items.find(item => item.value === defaultValue && !item.disabled)
    ?? items.find(item => !item.disabled)

  return (
    <RadixTabs.Root
      value={value}
      defaultValue={value === undefined ? fallback?.value : undefined}
      onValueChange={onValueChange}
      dir={dir}
      className={`min-w-0 ${className}`.trim()}
    >
      <RadixTabs.List
        className={`flex flex-wrap items-center gap-1 border-b border-line mb-4 ${items.length === 4 ? 'max-sm:grid max-sm:grid-cols-2 max-sm:items-stretch max-sm:[&>button]:px-2' : ''}`.trim()}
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
            className="min-h-11 min-w-11 max-w-full wrap-anywhere px-3 py-2 text-[14px] leading-(--ds-lh-14) font-medium text-muted rounded-t-control border-b-2 border-transparent enabled:hover:bg-subtle enabled:hover:text-text data-[state=active]:bg-accent-soft data-[state=active]:text-accent data-[state=active]:border-accent data-[state=active]:font-semibold cursor-pointer disabled:cursor-not-allowed disabled:opacity-60"
          >
            {item.label}
          </RadixTabs.Trigger>
        ))}
      </RadixTabs.List>
      {items.map(item => (
        <RadixTabs.Content key={item.value} value={item.value} forceMount={item.keep || undefined}
          className="min-w-0 rounded-control data-[state=inactive]:hidden">
          <RenderErrorBoundary>{item.content}</RenderErrorBoundary>
        </RadixTabs.Content>
      ))}
    </RadixTabs.Root>
  )
}
