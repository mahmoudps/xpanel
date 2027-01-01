import { useState, type ReactNode } from 'react'
import { Button, Dialog, ErrorState, Form } from '../components/index.ts'
import { toAsciiDigits } from '../lib/formatters.ts'
import { useI18n } from '../lib/i18n.tsx'

export interface FormDialogProps {
  readonly title: string
  readonly description?: string
  readonly submitLabel: string
  readonly destructive?: boolean
  readonly ready: boolean
  readonly onClose: () => void
  readonly onSubmit: () => Promise<unknown>
  readonly children: ReactNode
}

/** A small form in a dialog: it closes once the server took the change, and shows why it did not. */
export function FormDialog({ title, description, submitLabel, destructive, ready, onClose, onSubmit, children }: FormDialogProps) {
  const { t } = useI18n()
  const [busy, setBusy] = useState(false)
  const [failure, setFailure] = useState<string | null>(null)
  const submit = async () => {
    if (busy || !ready) return
    setBusy(true)
    setFailure(null)
    try {
      await onSubmit()
      onClose()
    } catch (err) {
      setFailure(err instanceof Error && err.message ? toAsciiDigits(err.message) : t('states.errorDefaultBody'))
      setBusy(false)
    }
  }
  return (
    <Dialog open busy={busy} onOpenChange={(open) => { if (!open) onClose() }} title={title} description={description}
      footer={(
        <>
          <Button variant="secondary" disabled={busy} onClick={onClose}>{t('common.cancel')}</Button>
          <Button variant={destructive ? 'danger' : 'primary'} loading={busy} disabled={busy || !ready} onClick={() => void submit()}>{submitLabel}</Button>
        </>
      )}>
      <Form className="ds-form" aria-label={title} onSubmit={() => void submit()}>
        {failure && <ErrorState message={failure} />}
        <fieldset disabled={busy} className="contents">{children}</fieldset>
      </Form>
    </Dialog>
  )
}
