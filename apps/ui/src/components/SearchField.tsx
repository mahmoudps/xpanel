import { Search, X } from 'lucide-react'
import type { Ref } from 'react'
import { useI18n } from '../lib/i18n.tsx'

export interface SearchFieldProps {
  readonly ref?: Ref<HTMLInputElement>
  readonly value: string
  readonly onChange: (value: string) => void
  /** Empties the field and says where the focus goes. */
  readonly onClear: () => void
  readonly placeholder: string
  /** The accessible name; the placeholder unless it needs more. */
  readonly label?: string
  /** The id of the list the field filters. */
  readonly controls: string
}

/** The search field of a table or a list, with its own clear button. Escape clears it too. */
export function SearchField({ ref, value, onChange, onClear, placeholder, label = placeholder, controls }: SearchFieldProps) {
  const { t } = useI18n()
  return (
    <div className="relative flex-auto basis-48 min-w-0 max-w-sm">
      <Search
        className="pointer-events-none absolute inset-s-3 top-1/2 -translate-y-1/2 size-4 text-muted"
        aria-hidden="true"
      />
      <input
        ref={ref}
        type="search"
        autoComplete="off"
        aria-controls={controls}
        value={value}
        onChange={e => onChange(e.target.value)}
        onKeyDown={e => {
          if (e.key === 'Escape' && value && !e.nativeEvent.isComposing) {
            e.preventDefault()
            e.stopPropagation()
            onClear()
          }
        }}
        placeholder={placeholder}
        aria-label={label}
        className="ds-input ds-input--search"
      />
      {value && (
        <button
          type="button"
          onClick={onClear}
          aria-label={`${t('common.clear')} — ${label}`}
          className="absolute inset-e-1 top-1/2 -translate-y-1/2 inline-flex items-center justify-center min-w-[44px] min-h-[44px] sm:min-w-[32px] sm:min-h-[32px] rounded-control text-muted hover:text-text cursor-pointer"
        >
          <X className="size-3.5" aria-hidden="true" />
        </button>
      )}
    </div>
  )
}
