import * as RadixSwitch from '@radix-ui/react-switch'
import { useId } from 'react'

export interface SwitchProps {
  readonly id?: string
  readonly checked: boolean
  readonly onCheckedChange: (checked: boolean) => void
  readonly label: string
  /** The row already names the item: the label is for screen readers only. */
  readonly labelHidden?: boolean
  readonly description?: string
  readonly disabled?: boolean
  readonly className?: string
}

export function Switch({
  id: providedId,
  checked,
  onCheckedChange,
  label,
  labelHidden = false,
  description,
  disabled = false,
  className = '',
}: SwitchProps) {
  const autoId = useId()
  const id = providedId ?? autoId

  return (
    <div className={`ds-switch flex items-center gap-4 min-h-11 ${className}`.trim()}>
      <div className={labelHidden ? 'sr-only' : 'min-w-0 flex-1 wrap-anywhere'}>
        <label htmlFor={id} className={`block text-[14px] leading-(--ds-lh-14) font-medium text-text ${disabled ? 'cursor-not-allowed' : 'cursor-pointer'}`}>
          {label}
        </label>
        {description && <p id={`${id}-description`} className="mt-1 text-[13px] leading-(--ds-lh-13) text-muted">{description}</p>}
      </div>
      <RadixSwitch.Root
        id={id}
        aria-describedby={description ? `${id}-description` : undefined}
        checked={checked}
        onCheckedChange={onCheckedChange}
        disabled={disabled}
        className="group relative inline-flex size-11 shrink-0 cursor-pointer items-center justify-center rounded-control disabled:opacity-60 disabled:cursor-not-allowed"
      >
        <span className="relative inline-flex h-6 w-11 shrink-0 items-center rounded-pill border border-line-strong bg-sunken transition-colors group-data-[state=checked]:bg-accent-fill group-data-[state=checked]:border-accent-fill">
          <RadixSwitch.Thumb className="block size-5 rounded-pill bg-muted data-[state=checked]:bg-on-accent transition-transform duration-(--dur-press) translate-x-px data-[state=checked]:translate-x-[21px] rtl:-translate-x-px rtl:data-[state=checked]:-translate-x-[21px]" />
        </span>
      </RadixSwitch.Root>
    </div>
  )
}
