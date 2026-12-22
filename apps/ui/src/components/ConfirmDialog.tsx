import { useEffect, useRef, useState } from 'react'
import { ApiError } from '../lib/api-client.ts'
import { useI18n } from '../lib/i18n.tsx'
import { Bdi } from './Bdi.tsx'
import { Button } from './Button.tsx'
import { Dialog } from './Dialog.tsx'
import { ErrorState } from './ErrorState.tsx'

/** A confirmation before a dangerous action names the item, the effect and whether it can be undone. */
export interface ConfirmDialogProps {
  readonly open: boolean
  readonly onOpenChange: (open: boolean) => void
  readonly title: string
  /** The effect; the dialog states from `reversible` whether it can be undone. */
  readonly description: string
  /** The item the action changes, shown as it is. */
  readonly targetLabel: string
  /** Whether the action can be undone afterwards. */
  readonly reversible: boolean
  readonly confirmLabel?: string
  readonly destructive?: boolean
  readonly onConfirm: () => Promise<void> | void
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
  reversible,
  confirmLabel,
  destructive = false,
  onConfirm,
}: ConfirmDialogProps) {
  const { t } = useI18n()
  const active = useRef(true)
  const [pending, setPending] = useState(false)
  const [error, setError] = useState<{ readonly message: string; readonly unknownOutcome: boolean } | null>(null)

  useEffect(() => {
    active.current = true
    return () => { active.current = false }
  }, [])

  const canConfirm = !pending && !error?.unknownOutcome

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
            data-dialog-initial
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
        {targetLabel.trim() && (
          <div className="rounded-control bg-subtle border border-line px-3 py-2 text-[13px] leading-(--ds-lh-13) font-mono text-text">
            <Bdi className="whitespace-pre-wrap wrap-anywhere">{targetLabel}</Bdi>
          </div>
        )}
        <p className={`text-[13px] font-medium ${reversible ? 'text-text-2' : 'text-bad'}`}>
          {t(reversible ? 'confirmDialog.reversible' : 'confirmDialog.permanent')}
        </p>
        {pending && <p role="status" className="text-[13px] text-text-2">{t('common.pending')}</p>}
        {error && <ErrorState message={error.message} unknownOutcome={error.unknownOutcome} />}
      </div>
    </Dialog>
  )
}
