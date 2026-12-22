import * as DialogPrimitive from '@radix-ui/react-dialog'
import { Check, ChevronsUpDown, Search, X } from 'lucide-react'
import { useEffect, useId, useLayoutEffect, useMemo, useRef, useState } from 'react'
import { useI18n } from '../lib/i18n.tsx'
import { Bdi } from './Bdi.tsx'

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
  const [activeValue, setActiveValue] = useState<string | null>(null)
  const listboxId = useId()
  const current = useRef<HTMLButtonElement>(null)
  const selected = options.find(option => option.value === value)
  const filtered = useMemo(() => filterOptions(options, query), [options, query])
  // A refresh may remove the highlighted account. Wait for a new selection before Enter.
  const index = activeValue === null ? 0 : filtered.findIndex(option => option.value === activeValue)
  const active = filtered[index]

  useEffect(() => {
    if (disabled) setOpen(false)
  }, [disabled])
  useLayoutEffect(() => {
    if (open) current.current?.scrollIntoView({ block: 'nearest' })
  }, [open, index, active?.value])

  const selectOption = (option: ComboboxOption) => {
    if (disabled) return
    setOpen(false)
    onChange(option.value)
  }

  return (
    <DialogPrimitive.Root
      open={open && !disabled}
      onOpenChange={next => {
        if (next) {
          setQuery('')
          setActiveValue(selected?.value ?? null)
        }
        setOpen(next)
      }}
    >
      <DialogPrimitive.Trigger asChild>
        <button
          id={id}
          type="button"
          disabled={disabled}
          aria-label={ariaLabel}
          data-placeholder={value ? undefined : ''}
          aria-describedby={ariaLabel && value ? `${listboxId}-value` : undefined}
          className={`ds-input inline-flex min-w-0 max-w-full items-center justify-between gap-2 text-start cursor-pointer ${className}`.trim()}
        >
          <span id={`${listboxId}-value`} className={value ? 'text-text truncate' : 'text-muted truncate'}>
            {/* A value the options leave out is still the one in use. */}
            {value ? optionLabel(selected ?? { value, label: value }) : placeholder ?? t('common.search')}
          </span>
          <ChevronsUpDown className="size-4 text-muted shrink-0" aria-hidden="true" />
        </button>
      </DialogPrimitive.Trigger>
      <DialogPrimitive.Portal>
        <DialogPrimitive.Overlay className="ds-overlay" />
        <DialogPrimitive.Content className="ds-palette" aria-describedby={undefined} aria-modal="true">
          <DialogPrimitive.Title className="sr-only">{ariaLabel ?? placeholder ?? t('common.search')}</DialogPrimitive.Title>
          <div className="flex items-center gap-2 ps-4 pe-2 py-2 border-b border-line">
            <Search className="size-4 text-muted shrink-0" aria-hidden="true" />
            <input
              type="text"
              role="combobox"
              dir="auto"
              autoComplete="off"
              spellCheck={false}
              value={query}
              onChange={event => {
                setQuery(event.target.value)
                setActiveValue(null)
              }}
              onKeyDown={event => {
                if (event.nativeEvent.isComposing || event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return
                if (event.key === 'Enter') {
                  event.preventDefault()
                  if (active) selectOption(active)
                } else if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
                  event.preventDefault()
                  if (filtered.length === 0) return
                  const delta = event.key === 'ArrowDown' ? 1 : -1
                  const start = index < 0 && delta === -1 ? 0 : index
                  setActiveValue(filtered[(start + delta + filtered.length) % filtered.length]!.value)
                }
              }}
              placeholder={searchPlaceholder ?? t('table.searchPlaceholder')}
              aria-label={searchPlaceholder ?? t('table.searchPlaceholder')}
              aria-autocomplete="list"
              aria-expanded={filtered.length > 0}
              aria-controls={listboxId}
              aria-activedescendant={active ? `${listboxId}-option-${index}` : undefined}
              className="min-w-0 flex-1 min-h-11 rounded-control bg-transparent text-text text-[16px] sm:text-[14px] leading-(--ds-lh-16) placeholder:text-muted"
            />
            <DialogPrimitive.Close className="ds-btn ds-btn--ghost ds-btn--icon shrink-0" aria-label={t('common.close')}>
              <X className="size-4" aria-hidden="true" />
            </DialogPrimitive.Close>
          </div>
          {filtered.length === 0 && (
            <p role="status" className="px-4 py-6 text-center text-[13px] leading-(--ds-lh-13) text-muted">
              {emptyMessage ?? t('shell.noSearchMatches')}
            </p>
          )}
          <ul
            hidden={filtered.length === 0}
            id={listboxId}
            role="listbox"
            aria-label={ariaLabel ?? placeholder ?? t('common.search')}
            className="min-h-0 overflow-y-auto overscroll-contain p-2 list-none space-y-1"
          >
            {filtered.map((option, idx) => {
              const isSelected = option.value === value
              const isActive = idx === index
              return (
                <li key={option.value} role="none">
                  <button
                    ref={isActive ? current : undefined}
                    id={`${listboxId}-option-${idx}`}
                    type="button"
                    role="option"
                    tabIndex={-1}
                    aria-selected={isSelected}
                    onMouseDown={event => event.preventDefault()}
                    onClick={() => selectOption(option)}
                    className={`w-full min-h-11 flex items-center gap-2 rounded-control px-3 py-2 text-start text-[14px] leading-(--ds-lh-14) cursor-pointer ${
                      isActive ? 'bg-accent-soft text-accent ring-2 ring-inset ring-focus' : 'text-text hover:bg-subtle'
                    }`}
                  >
                    <span className="min-w-0 flex-1 wrap-anywhere">
                      <span className="block font-medium">{optionLabel(option)}</span>
                      {option.description && (
                        <span className="block text-[13px] leading-(--ds-lh-13) text-text-2">
                          <bdi>{option.description}</bdi>
                        </span>
                      )}
                    </span>
                    {isSelected && <Check className="size-4 text-accent shrink-0" aria-hidden="true" />}
                  </button>
                </li>
              )
            })}
          </ul>
        </DialogPrimitive.Content>
      </DialogPrimitive.Portal>
    </DialogPrimitive.Root>
  )
}

function optionLabel(option: ComboboxOption) {
  return option.label === option.value ? <Bdi>{option.label}</Bdi> : <bdi>{option.label}</bdi>
}

// Preserve punctuation in hostnames and account IDs. A pasted exact ID takes precedence
// over another account whose name merely contains it.
export function filterOptions(options: readonly ComboboxOption[], query: string): readonly ComboboxOption[] {
  const needle = query.trim().toLowerCase()
  if (!needle) return options
  const exact: ComboboxOption[] = []
  const partial: ComboboxOption[] = []
  for (const option of options) {
    const id = option.value.toLowerCase()
    const label = option.label.toLowerCase()
    if (id === needle) exact.unshift(option)
    else if (label === needle) exact.push(option)
    else if (id.includes(needle) || label.includes(needle) || option.description?.toLowerCase().includes(needle)) {
      partial.push(option)
    }
  }
  return exact.concat(partial)
}
