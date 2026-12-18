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
  return value === '' ? EMPTY_SELECT_VALUE : value
}

export function fromRadixSelectValue(value: string): string {
  return value === EMPTY_SELECT_VALUE ? '' : value
}

export function resolveRadixSelectRootValue(
  value: string,
  options: readonly SelectOption[],
): string {
  if (value === '') {
    return options.some(opt => opt.value === '') ? EMPTY_SELECT_VALUE : ''
  }
  return value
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
        className={`ds-input inline-flex items-center justify-between gap-2 text-start cursor-pointer ${className}`.trim()}
      >
        <RadixSelect.Value placeholder={placeholder} />
        <ChevronDown className="size-4 shrink-0 text-muted pointer-events-none" aria-hidden="true" />
      </RadixSelect.Trigger>
      <RadixSelect.Portal>
        <RadixSelect.Content
          position="popper"
          sideOffset={4}
          className="z-[110] min-w-[var(--radix-select-trigger-width)] max-h-64 overflow-y-auto rounded-card border border-line bg-surface p-1 shadow-[var(--shadow)]"
        >
          <RadixSelect.Viewport>
            {options.map((opt) => {
              const itemValue = toRadixSelectValue(opt.value)
              return (
                <RadixSelect.Item
                  key={itemValue}
                  value={itemValue}
                  disabled={opt.disabled}
                  className="relative flex items-center justify-between gap-2 rounded-control px-3 py-2 text-[14px] leading-[22px] text-text cursor-pointer select-none outline-none data-[highlighted]:bg-subtle data-[state=checked]:font-semibold data-[disabled]:opacity-50 data-[disabled]:cursor-not-allowed"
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
