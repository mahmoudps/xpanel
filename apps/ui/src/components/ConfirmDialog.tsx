import { useEffect, useId, useRef, useState } from 'react'
import { ApiError } from '../lib/api-client.ts'
import { useI18n } from '../lib/i18n.tsx'
import { Bdi } from './Bdi.tsx'
import { Button } from './Button.tsx'
import { Dialog } from './Dialog.tsx'
import { ErrorState } from './ErrorState.tsx'
import { Field } from './Field.tsx'
import { Input } from './Input.tsx'

export interface ConfirmDialogProps {
  readonly open: boolean
  readonly onOpenChange: (open: boolean) => void
  readonly title: string
  readonly description: string
  readonly targetLabel?: string
  readonly requireTypedTarget?: boolean
  readonly confirmLabel?: string
  readonly destructive?: boolean
  readonly onConfirm: () => Promise<void> | void
}

export function confirmationMatches(required: boolean, target: string | undefined, typed: string): boolean {
  return !required || (Boolean(target?.trim()) && typed === target)
}

export function requiresReview(error: unknown): boolean {
  return error instanceof ApiError && (error.unknownOutcome || error.verificationRequired || error.stateChanged)
}

export function ConfirmDialog(props: ConfirmDialogProps) {
  return props.open ? <Confirmation key={props.targetLabel} {...props} /> : null
}

function Confirmation({
  open,
  onOpenChange,
  title,
  description,
  targetLabel,
  requireTypedTarget = false,
  confirmLabel,
  destructive = false,
  onConfirm,
}: ConfirmDialogProps) {
  const { t } = useI18n()
  const targetId = useId()
  const active = useRef(true)
  const [typed, setTyped] = useState('')
  const [pending, setPending] = useState(false)
  const [error, setError] = useState<{ readonly message: string; readonly unknownOutcome: boolean } | null>(null)

  useEffect(() => {
    active.current = true
    return () => { active.current = false }
  }, [])

  const hasTarget = Boolean(targetLabel?.trim())
  const canConfirm = !pending && !error?.unknownOutcome && confirmationMatches(requireTypedTarget, targetLabel, typed)

  const handleConfirm = async () => {
    if (!canConfirm) return
    setPending(true)
    setError(null)
    try {
      await onConfirm()
      // The parent can switch targets or close the dialog while a request is in flight.
      if (active.current) onOpenChange(false)
    } catch (err) {
      const message = err instanceof Error ? err.message : t('states.errorDefaultBody')
      setError({ message, unknownOutcome: requiresReview(err) })
    } finally {
      setPending(false)
    }
  }

  return (
    <Dialog
      open={open}
      onOpenChange={onOpenChange}
      busy={pending}
      title={title}
      description={description}
      footer={
        <>
          <Button
            variant="secondary"
            data-dialog-initial={requireTypedTarget && hasTarget ? undefined : true}
            onClick={() => onOpenChange(false)}
            disabled={pending}
          >
            {error?.unknownOutcome ? t('common.close') : t('common.cancel')}
          </Button>
          <Button
            variant={destructive ? 'danger' : 'primary'}
            onClick={() => {
              void handleConfirm()
            }}
            disabled={!canConfirm}
            loading={pending}
          >
            {confirmLabel ?? t('common.confirm')}
          </Button>
        </>
      }
    >
      <div className="space-y-4">
        {hasTarget && (
          <div id={targetId} className="rounded-control bg-subtle border border-line px-3 py-2 text-[13px] leading-(--ds-lh-13) font-mono text-text">
            <Bdi className="whitespace-pre-wrap wrap-anywhere">{targetLabel}</Bdi>
          </div>
        )}
        {requireTypedTarget && !hasTarget && <ErrorState message={t('common.unavailable')} />}
        {requireTypedTarget && hasTarget && (
          <Field label={t('common.typeTarget')} required>
            {({ id }) => (
              <Input
                id={id}
                value={typed}
                onChange={(e) => setTyped(e.target.value)}
                disabled={pending || error?.unknownOutcome}
                aria-describedby={targetId}
                autoComplete="off"
                required
                technicalLtr
                data-dialog-initial
              />
            )}
          </Field>
        )}
        {pending && <p role="status" className="text-[13px] text-text-2">{t('common.pending')}</p>}
        {error && <ErrorState message={error.message} unknownOutcome={error.unknownOutcome} />}
      </div>
    </Dialog>
  )
}
