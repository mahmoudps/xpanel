import { Eye, EyeOff, WandSparkles } from 'lucide-react'
import { forwardRef, useEffect, useId, useState, type InputHTMLAttributes } from 'react'
import { useI18n } from '../lib/i18n.tsx'
import { generatePassword } from '../lib/password-strength.ts'

export interface InputProps extends InputHTMLAttributes<HTMLInputElement> {
  readonly authSize?: boolean
  readonly technicalLtr?: boolean
  readonly allowPasswordToggle?: boolean
  /** Offers a random password for a new one: it is passed here and shown in the field. */
  readonly onGenerate?: (password: string) => void
}

export const Input = forwardRef<HTMLInputElement, InputProps>(function Input(
  {
    authSize = false,
    technicalLtr = false,
    allowPasswordToggle = false,
    onGenerate,
    type = 'text',
    className = '',
    dir,
    ...rest
  },
  ref,
) {
  const { t, dir: pageDir } = useI18n()
  const autoId = useId()
  const [revealed, setRevealed] = useState(false)
  const isPassword = type === 'password' && (allowPasswordToggle || Boolean(onGenerate))
  const resolvedType = isPassword && revealed && !rest.disabled ? 'text' : type
  const resolvedDir = dir ?? (technicalLtr ? 'ltr' : undefined)
  const opposite = resolvedDir && resolvedDir !== 'auto' && resolvedDir !== pageDir
  const technical = technicalLtr || type === 'password'
    ? { autoCapitalize: 'off', autoCorrect: 'off', spellCheck: false }
    : undefined
  useEffect(() => {
    if (rest.disabled || !isPassword) setRevealed(false)
  }, [rest.disabled, isPassword])
  useEffect(() => {
    if (!revealed) return
    const conceal = () => setRevealed(false)
    window.addEventListener('blur', conceal)
    return () => window.removeEventListener('blur', conceal)
  }, [revealed])

  const baseClass = [
    'ds-input min-w-0 max-w-full placeholder:text-muted',
    authSize ? 'ds-input--auth' : '',
    technicalLtr ? 'rtl:text-end font-mono' : '',
    isPassword ? (opposite ? (onGenerate ? 'ps-24' : 'ps-14') : onGenerate ? 'pe-24' : 'pe-14') : '',
    className,
  ]
    .filter(Boolean)
    .join(' ')

  if (!isPassword) {
    return <input ref={ref} type={resolvedType} dir={resolvedDir} className={baseClass} {...technical} {...rest} />
  }

  return (
    <div
      className="relative flex items-center min-w-0"
      data-revealed={revealed || undefined}
      onBlur={event => {
        if (!event.currentTarget.contains(event.relatedTarget)) setRevealed(false)
      }}
      onKeyDown={event => {
        if (revealed && event.key === 'Escape') {
          event.preventDefault()
          event.stopPropagation()
          setRevealed(false)
        }
      }}
    >
      <input ref={ref} type={resolvedType} dir={resolvedDir} className={baseClass} {...technical} {...rest} id={rest.id ?? autoId} />
      {onGenerate && (
        <button
          type="button"
          disabled={rest.disabled}
          aria-controls={rest.id ?? autoId}
          onClick={event => {
            event.currentTarget.focus({ preventScroll: true })
            onGenerate(generatePassword())
            setRevealed(true)
          }}
          aria-label={t('common.generatePassword')}
          title={t('common.generatePassword')}
          className={`absolute inset-e-12 ${authSize ? '' : 'sm:inset-e-10'} inline-flex items-center justify-center size-11 ${authSize ? '' : 'sm:size-9'} rounded-control text-muted enabled:hover:text-text enabled:hover:bg-subtle enabled:cursor-pointer disabled:cursor-not-allowed`}
        >
          <WandSparkles className="size-4" aria-hidden="true" />
        </button>
      )}
      <button
        type="button"
        disabled={rest.disabled}
        aria-controls={rest.id ?? autoId}
        onClick={event => {
          event.currentTarget.focus({ preventScroll: true })
          setRevealed(prev => !prev)
        }}
        aria-label={revealed ? t('common.hidePassword') : t('common.showPassword')}
        className={`absolute inset-e-1 inline-flex items-center justify-center size-11 ${authSize ? '' : 'sm:size-9'} rounded-control text-muted enabled:hover:text-text enabled:hover:bg-subtle enabled:cursor-pointer disabled:cursor-not-allowed`}
      >
        {revealed ? <EyeOff className="size-4" aria-hidden="true" /> : <Eye className="size-4" aria-hidden="true" />}
      </button>
    </div>
  )
})
