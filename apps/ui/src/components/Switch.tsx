import * as RadixSwitch from '@radix-ui/react-switch'
import { useId } from 'react'

export interface SwitchProps {
  readonly id?: string
  readonly checked: boolean
  readonly onCheckedChange: (checked: boolean) => void
  readonly label: string
  readonly description?: string
  readonly disabled?: boolean
  readonly className?: string
}

export function Switch({
  id: providedId,
  checked,
  onCheckedChange,
  label,
  description,
  disabled = false,
  className = '',
}: SwitchProps) {
  const autoId = useId()
  const id = providedId ?? autoId

  return (
    <div className={`flex items-start justify-between gap-4 min-h-[44px] py-1 ${className}`.trim()}>
      <div className="min-w-0 flex-1">
        <label htmlFor={id} className="block text-[14px] leading-[22px] font-medium text-text cursor-pointer">
          {label}
        </label>
        {description && <p className="mt-0.5 mb-0 text-[13px] leading-[20px] text-muted">{description}</p>}
      </div>
      <RadixSwitch.Root
        id={id}
        checked={checked}
        onCheckedChange={onCheckedChange}
        disabled={disabled}
        className="relative inline-flex h-6 w-11 shrink-0 cursor-pointer items-center rounded-pill border border-line-strong bg-sunken transition-colors data-[state=checked]:bg-accent-fill data-[state=checked]:border-accent-fill disabled:opacity-50 disabled:cursor-not-allowed"
      >
        <RadixSwitch.Thumb className="block size-5 rounded-pill bg-surface shadow-xs transition-transform translate-x-0.5 data-[state=checked]:translate-x-[21px] rtl:-translate-x-0.5 rtl:data-[state=checked]:-translate-x-[21px]" />
      </RadixSwitch.Root>
    </div>
  )
}
