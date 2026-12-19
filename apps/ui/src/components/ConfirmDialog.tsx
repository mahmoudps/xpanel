import { useEffect, useState } from 'react'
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

export function ConfirmDialog({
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
  const [typed, setTyped] = useState('')
  const [pending, setPending] = useState(false)
  const [error, setError] = useState<{ readonly message: string; readonly unknownOutcome: boolean } | null>(null)

  useEffect(() => {
    if (!open) {
      setTyped('')
      setPending(false)
      setError(null)
    }
  }, [open])

  const targetMatches = !requireTypedTarget || !targetLabel || typed.trim() === targetLabel.trim()
  const target = <Bdi className="[overflow-wrap:anywhere]">{targetLabel}</Bdi>

  const handleConfirm = async () => {
    if (pending || !targetMatches) return
    setPending(true)
    setError(null)
    try {
      await onConfirm()
      onOpenChange(false)
    } catch (err) {
      const message = err instanceof Error ? err.message : t('states.errorDefaultBody')
      const unknownOutcome = err instanceof ApiError ? err.unknownOutcome : false
      setError({ message, unknownOutcome })
    } finally {
      setPending(false)
    }
  }

  return (
    <Dialog
      open={open}
      onOpenChange={(next) => {
        if (!pending) onOpenChange(next)
      }}
      title={title}
      description={description}
      footer={
        <>
          <Button variant="secondary" onClick={() => onOpenChange(false)} disabled={pending}>
            {t('common.cancel')}
          </Button>
          <Button
            variant={destructive ? 'danger' : 'primary'}
            onClick={() => {
              void handleConfirm()
            }}
            disabled={pending || !targetMatches}
            loading={pending}
          >
            {confirmLabel ?? t('common.confirm')}
          </Button>
        </>
      }
    >
      <div className="space-y-4">
        {targetLabel && (
          <div className="rounded-control bg-subtle border border-line px-3 py-2 text-[13px] leading-[20px] font-mono text-text">
            {target}
          </div>
        )}
        {requireTypedTarget && targetLabel && (
          <Field label={target}>
            {({ id }) => (
              <Input
                id={id}
                value={typed}
                onChange={(e) => setTyped(e.target.value)}
                disabled={pending}
                placeholder={targetLabel}
                technicalLtr
                autoFocus
              />
            )}
          </Field>
        )}
        {error && <ErrorState message={error.message} unknownOutcome={error.unknownOutcome} />}
      </div>
    </Dialog>
  )
}
