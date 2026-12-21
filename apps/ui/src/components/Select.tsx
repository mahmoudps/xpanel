import * as RadixSelect from '@radix-ui/react-select'
import { Check, ChevronDown } from 'lucide-react'
import { useI18n } from '../lib/i18n.tsx'
import { Bdi } from './Bdi.tsx'

export interface SelectOption {
  readonly value: string
  readonly label: string
  /** Isolates a technical label (domain, path, IP) left-to-right. */
  readonly technical?: boolean
  readonly disabled?: boolean
}

export interface SelectProps {
  readonly id?: string
  readonly value: string
  readonly onValueChange: (value: string) => void
  readonly options: readonly SelectOption[]
  readonly placeholder?: string
  readonly ariaLabel?: string
  readonly ariaDescribedBy?: string
  readonly invalid?: boolean
  readonly disabled?: boolean
  readonly className?: string
}

const EMPTY_SELECT_VALUE = '__xpanel_select_empty__'

export function toRadixSelectValue(value: string): string {
  // An option can itself be named like the internal empty-value marker.
  return value === '' || value.startsWith(EMPTY_SELECT_VALUE) ? EMPTY_SELECT_VALUE + value : value
}

export function fromRadixSelectValue(value: string): string {
  return value.startsWith(EMPTY_SELECT_VALUE) ? value.slice(EMPTY_SELECT_VALUE.length) : value
}

export function resolveRadixSelectRootValue(
  value: string,
  options: readonly SelectOption[],
): string {
  if (value === '') {
    return options.some(opt => opt.value === '') ? EMPTY_SELECT_VALUE : ''
  }
  return toRadixSelectValue(value)
}

export function Select({
  id,
  value,
  onValueChange,
  options,
  placeholder,
  ariaLabel,
  ariaDescribedBy,
  invalid = false,
  disabled = false,
  className = '',
}: SelectProps) {
  const { dir } = useI18n()
  const rootValue = resolveRadixSelectRootValue(value, options)

  return (
    <RadixSelect.Root
      value={rootValue}
      onValueChange={next => onValueChange(fromRadixSelectValue(next))}
      dir={dir}
      disabled={disabled}
    >
      <RadixSelect.Trigger
        id={id}
        aria-label={ariaLabel}
        aria-describedby={ariaDescribedBy}
        aria-invalid={invalid || undefined}
        className={`ds-input inline-flex min-w-0 max-w-full items-center justify-between gap-2 text-start cursor-pointer [&>span]:truncate data-[placeholder]:text-muted ${className}`.trim()}
      >
        <RadixSelect.Value placeholder={placeholder} />
        <ChevronDown className="size-4 shrink-0 text-muted pointer-events-none" aria-hidden="true" />
      </RadixSelect.Trigger>
      <RadixSelect.Portal>
        <RadixSelect.Content
          position="popper"
          sideOffset={4}
          collisionPadding={8}
          onKeyDown={event => {
            // Enter chose the option. It must not also press the first button of a dialog the choice opens.
            if (event.key === 'Enter') event.preventDefault()
          }}
          className="z-[110] min-w-[min(var(--radix-select-trigger-width),var(--radix-select-content-available-width))] max-w-(--radix-select-content-available-width) max-h-[min(20rem,var(--radix-select-content-available-height))] overflow-hidden rounded-card border border-line bg-surface p-1 shadow-[var(--shadow)]"
        >
          <RadixSelect.Viewport className="overscroll-contain">
            {options.map((opt) => {
              const itemValue = toRadixSelectValue(opt.value)
              return (
                <RadixSelect.Item
                  key={itemValue}
                  value={itemValue}
                  disabled={opt.disabled}
                  className="relative flex min-h-11 sm:min-h-9 items-center justify-between gap-2 rounded-control px-3 py-2 text-start wrap-anywhere text-[14px] leading-(--ds-lh-14) text-text cursor-pointer select-none data-[highlighted]:bg-accent-soft data-[highlighted]:ring-2 data-[highlighted]:ring-inset data-[highlighted]:ring-focus data-[state=checked]:font-semibold data-[disabled]:text-muted data-[disabled]:cursor-not-allowed"
                >
                  <RadixSelect.ItemText>{opt.technical ? <Bdi>{opt.label}</Bdi> : opt.label}</RadixSelect.ItemText>
                  <RadixSelect.ItemIndicator className="text-accent shrink-0">
                    <Check className="size-4" aria-hidden="true" />
                  </RadixSelect.ItemIndicator>
                </RadixSelect.Item>
              )
            })}
          </RadixSelect.Viewport>
        </RadixSelect.Content>
      </RadixSelect.Portal>
    </RadixSelect.Root>
  )
}
