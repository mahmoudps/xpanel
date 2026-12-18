import { useState, type FormEvent } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Dialog } from '../../../components/Dialog.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Field } from '../../../components/Field.tsx'
import { Input } from '../../../components/Input.tsx'
import { Select } from '../../../components/Select.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { ApiError } from '../../../lib/api-client.ts'
import { revokeContactShare, shareContact, type PimContact } from './pim-api.ts'
import { usePimI18n } from './pim-i18n.ts'

const EMAIL_RE = /^[^\s@/\\]+@[^\s@/\\]+$/

export interface ContactShareDialogProps {
  /** The live contact being shared; null closes the dialog or means it was removed. */
  readonly contact: PimContact | null
  readonly open: boolean
  readonly onOpenChange: (open: boolean) => void
  readonly onChanged: () => Promise<void>
}

/** Grants and revokes other mailboxes of the account access to one own contact. */
export function ContactShareDialog({ contact, open, onOpenChange, onChanged }: ContactShareDialogProps) {
  const { t, pt } = usePimI18n()
  const { pushToast } = useToast()
  const [recipient, setRecipient] = useState('')
  const [permission, setPermission] = useState<'read' | 'read-write'>('read')
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<{ readonly message: string; readonly unknownOutcome: boolean } | null>(null)

  // Each change sends the revision of the contact as last read; the page reloads after it.
  const run = async (change: (c: PimContact) => Promise<unknown>, done: string, principal: string) => {
    if (!contact || busy) return false
    setBusy(true)
    setError(null)
    try {
      await change(contact)
      pushToast({ title: done, description: principal, tone: 'ok' })
      await onChanged()
      return true
    } catch (err) {
      if (err instanceof ApiError) {
        setError({
          message: err.status === 409 ? pt('pim.conflictError') : err.unknownOutcome ? pt('pim.unknownOutcome') : err.message,
          unknownOutcome: err.unknownOutcome,
        })
      } else {
        setError({ message: t('states.errorDefaultBody'), unknownOutcome: false })
      }
      return false
    } finally {
      setBusy(false)
    }
  }

  const handleAdd = async (e: FormEvent) => {
    e.preventDefault()
    const principal = recipient.trim().toLowerCase()
    if (!EMAIL_RE.test(principal)) {
      setError({ message: pt('contacts.shareRecipientInvalid'), unknownOutcome: false })
      return
    }
    const ok = await run(
      c => shareContact(c.id, { principal, permission, expectedRevision: c.revision }),
      pt('contacts.shareAdded'),
      principal,
    )
    if (ok) setRecipient('')
  }

  return (
    <Dialog
      open={open}
      onOpenChange={(next) => {
        if (!busy) onOpenChange(next)
      }}
      title={contact ? `${pt('contacts.shareTitle')}: ${contact.fullName}` : pt('contacts.shareTitle')}
      description={pt('contacts.shareDesc')}
      footer={
        <Button variant="secondary" onClick={() => onOpenChange(false)} disabled={busy}>
          {t('common.close')}
        </Button>
      }
    >
      {!contact ? (
        <ErrorState message={pt('contacts.shareGone')} />
      ) : (
        <div className="space-y-6">
          {error && <ErrorState message={error.message} unknownOutcome={error.unknownOutcome} />}

          <form className="ds-form" onSubmit={(e) => { void handleAdd(e) }}>
            <Field label={pt('settings.calShareRecipient')} required>
              {({ id }) => (
                <Input
                  id={id}
                  type="email"
                  value={recipient}
                  onChange={(e) => setRecipient(e.target.value)}
                  placeholder={pt('settings.calShareRecipientPlaceholder')}
                  technicalLtr
                  maxLength={254}
                  disabled={busy}
                />
              )}
            </Field>
            <Field label={pt('settings.calSharePermission')} required>
              {({ id }) => (
                <Select
                  id={id}
                  value={permission}
                  onValueChange={(val) => setPermission(val === 'read-write' ? 'read-write' : 'read')}
                  options={[
                    { value: 'read', label: pt('pim.readOnly') },
                    { value: 'read-write', label: pt('pim.readWrite') },
                  ]}
                  disabled={busy}
                />
              )}
            </Field>
            <div className="flex justify-end">
              <Button type="submit" variant="primary" loading={busy} disabled={busy}>
                {t('common.save')}
              </Button>
            </div>
          </form>

          <div className="pt-4 border-t border-line space-y-2">
            {contact.shares.length === 0 ? (
              <p className="text-[13px] leading-[20px] text-muted">{pt('contacts.shareEmpty')}</p>
            ) : (
              <ul className="space-y-2 p-0 list-none">
                {contact.shares.map((share) => (
                  <li
                    key={share.principal}
                    className="rounded-control border border-line bg-subtle p-3 flex flex-wrap items-center justify-between gap-2"
                  >
                    <div className="min-w-0 space-y-1">
                      <div className="text-[13px] leading-[20px] font-semibold text-text">
                        <Bdi>{share.principal}</Bdi>
                      </div>
                      <StatusBadge
                        tone={share.permission === 'read-write' ? 'info' : 'neutral'}
                        label={share.permission === 'read-write' ? pt('pim.readWrite') : pt('pim.readOnly')}
                      />
                    </div>
                    <Button
                      variant="danger"
                      size="sm"
                      disabled={busy}
                      aria-label={`${pt('settings.calRevoke')}: ${share.principal}`}
                      onClick={() => {
                        void run(
                          c => revokeContactShare(c.id, { principal: share.principal, expectedRevision: c.revision }),
                          pt('contacts.shareRevoked'),
                          share.principal,
                        )
                      }}
                    >
                      {pt('settings.calRevoke')}
                    </Button>
                  </li>
                ))}
              </ul>
            )}
          </div>
        </div>
      )}
    </Dialog>
  )
}
