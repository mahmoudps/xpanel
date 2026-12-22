import { Plus, Trash2 } from 'lucide-react'
import { useEffect, useMemo, useState, type FormEvent } from 'react'
import { Button } from '../../../components/Button.tsx'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { Drawer } from '../../../components/Drawer.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Field } from '../../../components/Field.tsx'
import { Input } from '../../../components/Input.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { ApiError } from '../../../lib/api-client.ts'
import {
  createContact,
  createContactGroup,
  deleteContact,
  setContactGroups,
  updateContact,
  type PimContact,
  type PimContactGroupsSnapshot,
} from './pim-api.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import './messages.ts'

export interface ContactDrawerProps {
  readonly open: boolean
  readonly onOpenChange: (open: boolean) => void
  readonly mailbox: string | null
  readonly editingContact: PimContact | null
  readonly availableGroups: readonly string[]
  readonly groupsSnapshot: PimContactGroupsSnapshot | null
  readonly onChanged: () => Promise<void> | void
}

const EMAIL_RE = /^[^\s@/\\]+@[^\s@/\\]+$/

export function ContactDrawer({
  open,
  onOpenChange,
  mailbox,
  editingContact,
  availableGroups,
  groupsSnapshot,
  onChanged,
}: ContactDrawerProps) {
  const { t } = useI18n()
  const { pushToast } = useToast()

  const [fullName, setFullName] = useState('')
  const [email, setEmail] = useState('')
  const [phone, setPhone] = useState('')
  const [organization, setOrganization] = useState('')
  const [title, setTitle] = useState('')
  const [selectedGroups, setSelectedGroups] = useState<readonly string[]>([])
  const [newGroupName, setNewGroupName] = useState('')

  const [saving, setSaving] = useState(false)
  const [confirmDeleteOpen, setConfirmDeleteOpen] = useState(false)
  const [formError, setFormError] = useState<{ readonly message: string; readonly unknownOutcome: boolean } | null>(null)
  const [fieldErrors, setFieldErrors] = useState<Readonly<Record<string, string>>>({})

  const isOwned = useMemo(() => {
    if (!editingContact) return true
    if (!mailbox) return true
    return editingContact.owner.toLowerCase() === mailbox.toLowerCase()
  }, [editingContact, mailbox])

  const canWriteFields = useMemo(() => {
    if (!editingContact || isOwned || !mailbox) return true
    return editingContact.shares.some(
      s => s.principal.toLowerCase() === mailbox.toLowerCase() && s.permission === 'read-write',
    )
  }, [editingContact, isOwned, mailbox])

  const readOnly = Boolean(editingContact && !canWriteFields)

  useEffect(() => {
    if (!open) return
    setFormError(null)
    setFieldErrors({})
    setNewGroupName('')
    if (editingContact) {
      setFullName(editingContact.fullName)
      setEmail(editingContact.email)
      setPhone(editingContact.phone)
      setOrganization(editingContact.organization)
      setTitle(editingContact.title)
      setSelectedGroups(editingContact.groups)
    } else {
      setFullName('')
      setEmail('')
      setPhone('')
      setOrganization('')
      setTitle('')
      setSelectedGroups([])
    }
  }, [open, editingContact])

  const allGroupChoices = useMemo(() => {
    const set = new Set<string>(availableGroups)
    for (const g of selectedGroups) set.add(g)
    return [...set].sort((a, b) => a.localeCompare(b))
  }, [availableGroups, selectedGroups])

  const toggleGroup = (name: string) => {
    if (!isOwned || readOnly || saving) return
    setSelectedGroups(prev =>
      prev.includes(name) ? prev.filter(item => item !== name) : [...prev, name],
    )
  }

  const handleAddInlineGroup = () => {
    const trimmed = newGroupName.trim()
    if (!trimmed || !isOwned || readOnly || saving) return
    if (!selectedGroups.includes(trimmed)) {
      setSelectedGroups(prev => [...prev, trimmed])
    }
    setNewGroupName('')
  }

  const handleSubmit = async (e?: FormEvent) => {
    e?.preventDefault()
    if (saving || readOnly) return

    const nextErrors: Record<string, string> = {}
    const cleanName = fullName.trim()
    const cleanEmail = email.trim().toLowerCase()
    const cleanPhone = phone.trim()
    const cleanOrg = organization.trim()
    const cleanTitle = title.trim()

    if (!cleanName) {
      nextErrors.fullName = t('xmailPim.contacts.errNameRequired')
    }
    if (cleanEmail && !EMAIL_RE.test(cleanEmail)) {
      nextErrors.email = t('xmailPim.contacts.errEmailInvalid')
    }

    if (Object.keys(nextErrors).length > 0) {
      setFieldErrors(nextErrors)
      return
    }

    setFieldErrors({})
    setFormError(null)
    setSaving(true)

    try {
      let currentContact: PimContact
      const textChanged = !editingContact
        || editingContact.fullName !== cleanName
        || editingContact.email !== cleanEmail
        || editingContact.phone !== cleanPhone
        || editingContact.organization !== cleanOrg
        || editingContact.title !== cleanTitle

      if (!editingContact) {
        currentContact = await createContact({
          fullName: cleanName,
          email: cleanEmail,
          phone: cleanPhone,
          organization: cleanOrg,
          title: cleanTitle,
        })
      } else if (textChanged) {
        currentContact = await updateContact(editingContact.id, {
          fullName: cleanName,
          email: cleanEmail,
          phone: cleanPhone,
          organization: cleanOrg,
          title: cleanTitle,
          expectedRevision: editingContact.revision,
        })
      } else {
        currentContact = editingContact
      }

      const targetGroups = [...selectedGroups].sort()
      const existingGroups = [...(editingContact?.groups ?? [])].sort()
      const groupsChanged = isOwned && JSON.stringify(targetGroups) !== JSON.stringify(existingGroups)

      if (groupsChanged && groupsSnapshot) {
        let latestRevision = groupsSnapshot.revision
        const existingGroupNames = new Set(groupsSnapshot.groups.map(g => g.name))
        for (const groupName of selectedGroups) {
          if (!existingGroupNames.has(groupName)) {
            const createdSnap = await createContactGroup(groupName, [], latestRevision)
            latestRevision = createdSnap.revision
            existingGroupNames.add(groupName)
          }
        }
        await setContactGroups(currentContact.id, selectedGroups, currentContact.revision)
      }

      pushToast({
        title: editingContact ? t('xmailPim.contacts.updated') : t('xmailPim.contacts.created'),
        description: cleanName,
        tone: 'ok',
      })
      await onChanged()
      onOpenChange(false)
    } catch (err) {
      if (err instanceof ApiError) {
        if (err.status === 409) {
          setFormError({ message: t('xmailPim.pim.conflictError'), unknownOutcome: false })
        } else {
          setFormError({
            message: err.unknownOutcome ? t('xmailPim.pim.unknownOutcome') : err.message,
            unknownOutcome: err.unknownOutcome,
          })
        }
      } else {
        setFormError({ message: t('states.errorDefaultBody'), unknownOutcome: false })
      }
    } finally {
      setSaving(false)
    }
  }

  const handleDelete = async () => {
    if (!editingContact || !isOwned) return
    await deleteContact(editingContact.id, editingContact.revision)
    pushToast({
      title: t('xmailPim.contacts.deleted'),
      description: editingContact.fullName,
      tone: 'ok',
    })
    await onChanged()
    onOpenChange(false)
  }

  return (
    <>
      <Drawer
        open={open}
        onOpenChange={(next) => {
          if (!saving) onOpenChange(next)
        }}
        title={editingContact ? t('xmailPim.contacts.editContact') : t('xmailPim.contacts.addContact')}
        description={editingContact ? t('xmailPim.contacts.drawerEditDesc') : t('xmailPim.contacts.drawerCreateDesc')}
        footer={
          <div className="flex w-full flex-wrap items-center justify-between gap-3">
            <div>
              {editingContact && isOwned && (
                <Button
                  variant="danger"
                  size="sm"
                  leadingIcon={<Trash2 className="size-4" />}
                  onClick={() => setConfirmDeleteOpen(true)}
                  disabled={saving}
                >
                  {t('common.delete')}
                </Button>
              )}
            </div>
            <div className="flex items-center gap-3">
              <Button variant="secondary" onClick={() => onOpenChange(false)} disabled={saving}>
                {t('common.cancel')}
              </Button>
              {!readOnly && (
                <Button
                  variant="primary"
                  loading={saving}
                  disabled={saving}
                  onClick={() => {
                    void handleSubmit()
                  }}
                >
                  {saving ? t('common.saving') : t('common.save')}
                </Button>
              )}
            </div>
          </div>
        }
      >
        <form
          className="ds-form"
          onSubmit={(e) => {
            void handleSubmit(e)
          }}
        >
          {readOnly && (
            <div className="rounded-control border border-warn-line bg-warn-soft p-3 flex items-center justify-between gap-2">
              <span className="text-[13px] leading-[20px] text-text">{t('xmailPim.contacts.drawerReadOnly')}</span>
              <StatusBadge tone="warn" label={t('xmailPim.pim.readOnly')} />
            </div>
          )}

          {formError && (
            <ErrorState
              message={formError.message}
              unknownOutcome={formError.unknownOutcome}
            />
          )}

          <Field label={t('xmailPim.contacts.fieldFullName')} required error={fieldErrors.fullName}>
            {({ id, describedBy, invalid }) => (
              <Input
                id={id}
                value={fullName}
                onChange={(e) => setFullName(e.target.value)}
                placeholder={t('xmailPim.contacts.fieldFullNamePlaceholder')}
                aria-describedby={describedBy}
                aria-invalid={invalid || undefined}
                disabled={readOnly || saving}
                maxLength={200}
                autoFocus
              />
            )}
          </Field>

          <Field label={t('xmailPim.contacts.fieldEmail')} error={fieldErrors.email}>
            {({ id, describedBy, invalid }) => (
              <Input
                id={id}
                type="email"
                value={email}
                onChange={(e) => setEmail(e.target.value)}
                placeholder={t('xmailPim.contacts.fieldEmailPlaceholder')}
                aria-describedby={describedBy}
                aria-invalid={invalid || undefined}
                disabled={readOnly || saving}
                technicalLtr
                maxLength={254}
              />
            )}
          </Field>

          <Field label={t('xmailPim.contacts.fieldPhone')}>
            {({ id, describedBy, invalid }) => (
              <Input
                id={id}
                type="tel"
                value={phone}
                onChange={(e) => setPhone(e.target.value)}
                placeholder={t('xmailPim.contacts.fieldPhonePlaceholder')}
                aria-describedby={describedBy}
                aria-invalid={invalid || undefined}
                disabled={readOnly || saving}
                technicalLtr
                className="tabular-nums"
                maxLength={100}
              />
            )}
          </Field>

          <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
            <Field label={t('xmailPim.contacts.fieldOrganization')}>
              {({ id, describedBy, invalid }) => (
                <Input
                  id={id}
                  value={organization}
                  onChange={(e) => setOrganization(e.target.value)}
                  placeholder={t('xmailPim.contacts.fieldOrganizationPlaceholder')}
                  aria-describedby={describedBy}
                  aria-invalid={invalid || undefined}
                  disabled={readOnly || saving}
                  maxLength={200}
                />
              )}
            </Field>

            <Field label={t('xmailPim.contacts.fieldTitle')}>
              {({ id, describedBy, invalid }) => (
                <Input
                  id={id}
                  value={title}
                  onChange={(e) => setTitle(e.target.value)}
                  placeholder={t('xmailPim.contacts.fieldTitlePlaceholder')}
                  aria-describedby={describedBy}
                  aria-invalid={invalid || undefined}
                  disabled={readOnly || saving}
                  maxLength={200}
                />
              )}
            </Field>
          </div>

          {isOwned && groupsSnapshot && (
            <div className="ds-field pt-2 border-t border-line">
              <span className="text-[14px] leading-[22px] font-medium text-text">
                {t('xmailPim.contacts.fieldGroups')}
              </span>

              {allGroupChoices.length > 0 && (
                <div className="flex flex-wrap gap-2">
                  {allGroupChoices.map((group) => {
                    const active = selectedGroups.includes(group)
                    return (
                      <button
                        key={group}
                        type="button"
                        aria-pressed={active}
                        onClick={() => toggleGroup(group)}
                        disabled={saving}
                        className={`min-h-[36px] px-3 py-1 rounded-pill border text-[13px] leading-[20px] font-medium cursor-pointer transition-colors ${
                          active
                            ? 'bg-accent-soft border-accent-line text-accent font-semibold'
                            : 'bg-surface border-line text-text-2 hover:bg-subtle'
                        }`}
                      >
                        {group}
                      </button>
                    )
                  })}
                </div>
              )}

              <div className="flex items-center gap-2 pt-1">
                <Input
                  value={newGroupName}
                  onChange={(e) => setNewGroupName(e.target.value)}
                  placeholder={t('xmailPim.contacts.newGroupPlaceholder')}
                  aria-label={t('xmailPim.contacts.newGroupPlaceholder')}
                  disabled={saving}
                  maxLength={64}
                  onKeyDown={(e) => {
                    if (e.key === 'Enter') {
                      e.preventDefault()
                      handleAddInlineGroup()
                    }
                  }}
                />
                <Button
                  variant="secondary"
                  size="sm"
                  leadingIcon={<Plus className="size-4" />}
                  onClick={handleAddInlineGroup}
                  disabled={saving || !newGroupName.trim()}
                >
                  {t('common.add')}
                </Button>
              </div>
            </div>
          )}
        </form>
      </Drawer>

      {editingContact && (
        <ConfirmDialog
          reversible={false}
          open={confirmDeleteOpen}
          onOpenChange={setConfirmDeleteOpen}
          title={t('xmailPim.contacts.deleteTitle')}
          description={t('xmailPim.contacts.deleteBody')}
          targetLabel={editingContact.fullName}
          confirmLabel={t('common.delete')}
          destructive
          onConfirm={handleDelete}
        />
      )}
    </>
  )
}
