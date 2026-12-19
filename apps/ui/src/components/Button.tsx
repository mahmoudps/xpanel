import { Loader2 } from 'lucide-react'
import { forwardRef, type ButtonHTMLAttributes, type ReactNode } from 'react'

export type ButtonVariant = 'primary' | 'secondary' | 'ghost' | 'danger'
export type ButtonSize = 'sm' | 'md' | 'lg'

export interface ButtonProps extends ButtonHTMLAttributes<HTMLButtonElement> {
  readonly variant?: ButtonVariant
  readonly size?: ButtonSize
  readonly iconOnly?: boolean
  readonly loading?: boolean
  readonly leadingIcon?: ReactNode
  readonly trailingIcon?: ReactNode
}

export const Button = forwardRef<HTMLButtonElement, ButtonProps>(function Button(
  {
    variant = 'secondary',
    size = 'md',
    iconOnly = false,
    loading = false,
    leadingIcon,
    trailingIcon,
    className = '',
    disabled,
    type = 'button',
    children,
    ...rest
  },
  ref,
) {
  const variantClass = `ds-btn--${variant}`
  const sizeClass = size === 'md' ? '' : `ds-btn--${size}`
  const iconClass = iconOnly ? 'ds-btn--icon' : ''
  const classes = ['ds-btn max-w-full wrap-anywhere', variantClass, sizeClass, iconClass, className].filter(Boolean).join(' ')

  return (
    <button
      ref={ref}
      type={type}
      className={classes}
      {...rest}
      disabled={disabled || loading}
      aria-busy={loading || rest['aria-busy']}
      aria-disabled={disabled || loading || rest['aria-disabled']}
    >
      {loading ? (
        <Loader2 className="size-4 shrink-0 motion-safe:animate-spin" aria-hidden="true" />
      ) : leadingIcon && <span className="inline-flex shrink-0 items-center" aria-hidden="true">{leadingIcon}</span>}
      {iconOnly && loading ? <span className="sr-only">{children}</span> : children}
      {!loading && trailingIcon && <span className="inline-flex shrink-0 items-center" aria-hidden="true">{trailingIcon}</span>}
    </button>
  )
})
