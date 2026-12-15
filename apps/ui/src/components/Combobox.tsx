import * as DialogPrimitive from '@radix-ui/react-dialog'
import { Check, ChevronsUpDown, Search } from 'lucide-react'
import { useId, useMemo, useState } from 'react'
import { useI18n } from '../lib/i18n.tsx'

export interface ComboboxOption {
  readonly value: string
  readonly label: string
  readonly description?: string
}

export interface ComboboxProps {
  readonly id?: string
  readonly value: string
  readonly onChange: (value: string) => void
  readonly options: readonly ComboboxOption[]
  readonly placeholder?: string
  readonly searchPlaceholder?: string
  readonly emptyMessage?: string
  readonly ariaLabel?: string
  readonly disabled?: boolean
  readonly className?: string
}

export function Combobox({
  id,
  value,
  onChange,
  options,
  placeholder,
  searchPlaceholder,
  emptyMessage,
  ariaLabel,
  disabled = false,
  className = '',
}: ComboboxProps) {
  const { t } = useI18n()
  const [open, setOpen] = useState(false)
  const [query, setQuery] = useState('')
  const [activeIndex, setActiveIndex] = useState(0)
  const listboxId = useId()

  const selected = useMemo(() => options.find(opt => opt.value === value) ?? null, [options, value])

  const filtered = useMemo(() => {
    const q = query.trim().toLowerCase()
    if (!q) return options
    return options.filter(
      opt => opt.label.toLowerCase().includes(q) || opt.value.toLowerCase().includes(q) || opt.description?.toLowerCase().includes(q),
    )
  }, [options, query])

  const selectOption = (nextValue: string) => {
    onChange(nextValue)
    setOpen(false)
    setQuery('')
  }

  return (
    <DialogPrimitive.Root
      open={open}
      onOpenChange={(nextOpen) => {
        setOpen(nextOpen)
        if (!nextOpen) setQuery('')
        else setActiveIndex(0)
      }}
    >
      <DialogPrimitive.Trigger asChild>
        <button
          id={id}
          type="button"
          disabled={disabled}
          aria-label={ariaLabel}
          aria-expanded={open}
          aria-haspopup="listbox"
          className={`ds-input inline-flex items-center justify-between gap-2 text-start cursor-pointer ${className}`.trim()}
        >
          <span className={selected ? 'text-text truncate' : 'text-muted truncate'}>
            {selected?.label ?? placeholder ?? t('common.search')}
          </span>
          <ChevronsUpDown className="size-4 text-muted shrink-0" aria-hidden="true" />
        </button>
      </DialogPrimitive.Trigger>
      <DialogPrimitive.Portal>
        <DialogPrimitive.Overlay className="ds-overlay" />
        <DialogPrimitive.Content
          aria-label={ariaLabel ?? t('common.search')}
          className="ds-palette"
        >
          <DialogPrimitive.Title className="sr-only">{ariaLabel ?? t('common.search')}</DialogPrimitive.Title>
          <div className="flex items-center gap-2 px-4 py-3 border-b border-line">
            <Search className="size-4 text-muted shrink-0" aria-hidden="true" />
            <input
              type="text"
              value={query}
              onChange={(e) => {
                setQuery(e.target.value)
                setActiveIndex(0)
              }}
              onKeyDown={(e) => {
                if (e.key === 'ArrowDown') {
                  e.preventDefault()
                  setActiveIndex(prev => (filtered.length === 0 ? 0 : (prev + 1) % filtered.length))
                } else if (e.key === 'ArrowUp') {
                  e.preventDefault()
                  setActiveIndex(prev => (filtered.length === 0 ? 0 : (prev - 1 + filtered.length) % filtered.length))
                } else if (e.key === 'Enter' && filtered[activeIndex]) {
                  e.preventDefault()
                  selectOption(filtered[activeIndex]!.value)
                }
              }}
              placeholder={searchPlaceholder ?? t('table.searchPlaceholder')}
              aria-label={searchPlaceholder ?? t('table.searchPlaceholder')}
              aria-controls={filtered.length > 0 ? listboxId : undefined}
              className="w-full bg-transparent text-text text-[14px] leading-[22px] outline-none"
              autoFocus
            />
          </div>
          {filtered.length === 0 ? (
            <div className="px-3 py-6 text-center text-[13px] text-muted">
              {emptyMessage ?? t('shell.noSearchMatches')}
            </div>
          ) : (
            <ul
              id={listboxId}
              role="listbox"
              aria-label={ariaLabel ?? t('common.search')}
              className="max-h-72 overflow-y-auto p-2 m-0 list-none space-y-1"
            >
              {filtered.map((opt, idx) => {
                const isSelected = opt.value === value
                const isActive = idx === activeIndex
                return (
                  <li key={opt.value} role="none">
                    <button
                      type="button"
                      role="option"
                      aria-selected={isSelected}
                      onClick={() => selectOption(opt.value)}
                      className={`w-full flex items-center justify-between gap-2 rounded-control px-3 py-2 text-start text-[14px] leading-[22px] cursor-pointer ${
                        isActive ? 'bg-accent-soft text-accent' : 'text-text hover:bg-subtle'
                      }`}
                    >
                      <span className="min-w-0 flex-1">
                        <span className="block truncate font-medium">{opt.label}</span>
                        {opt.description && (
                          <span className="block truncate text-[12px] text-muted">{opt.description}</span>
                        )}
                      </span>
                      {isSelected && <Check className="size-4 text-accent shrink-0" aria-hidden="true" />}
                    </button>
                  </li>
                )
              })}
            </ul>
          )}
        </DialogPrimitive.Content>
      </DialogPrimitive.Portal>
    </DialogPrimitive.Root>
  )
}
