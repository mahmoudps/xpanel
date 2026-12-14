import { Eye, EyeOff } from 'lucide-react'
import { forwardRef, useState, type InputHTMLAttributes } from 'react'
import { useI18n } from '../lib/i18n.tsx'

export interface InputProps extends InputHTMLAttributes<HTMLInputElement> {
  readonly authSize?: boolean
  readonly technicalLtr?: boolean
  readonly allowPasswordToggle?: boolean
}

export const Input = forwardRef<HTMLInputElement, InputProps>(function Input(
  {
    authSize = false,
    technicalLtr = false,
    allowPasswordToggle = false,
    type = 'text',
    className = '',
    dir,
    ...rest
  },
  ref,
) {
  const { t } = useI18n()
  const [revealed, setRevealed] = useState(false)
  const isPassword = type === 'password' && allowPasswordToggle
  const resolvedType = isPassword && revealed ? 'text' : type
  const resolvedDir = dir ?? (technicalLtr ? 'ltr' : undefined)

  const baseClass = [
    'ds-input',
    authSize ? 'ds-input--auth' : '',
    technicalLtr ? 'rtl:text-end font-mono' : '',
    isPassword ? 'pe-12' : '',
    className,
  ]
    .filter(Boolean)
    .join(' ')

  if (!isPassword) {
    return <input ref={ref} type={resolvedType} dir={resolvedDir} className={baseClass} {...rest} />
  }

  return (
    <div className="relative flex items-center">
      <input ref={ref} type={resolvedType} dir={resolvedDir} className={baseClass} {...rest} />
      <button
        type="button"
        onClick={() => setRevealed(prev => !prev)}
        aria-label={revealed ? t('common.hidePassword') : t('common.showPassword')}
        aria-pressed={revealed}
        className="absolute inset-e-1 inline-flex items-center justify-center min-w-[44px] min-h-[44px] sm:min-w-[36px] sm:min-h-[36px] rounded-control text-muted hover:text-text hover:bg-subtle cursor-pointer"
      >
        {revealed ? <EyeOff className="size-4" aria-hidden="true" /> : <Eye className="size-4" aria-hidden="true" />}
      </button>
    </div>
  )
})
