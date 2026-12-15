import { Check, Pencil, Plus, Trash2 } from 'lucide-react'
import { useCallback, useEffect, useMemo, useState, type FormEvent } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { DataTable, type DataTableColumn } from '../../../components/DataTable.tsx'
import { Dialog } from '../../../components/Dialog.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Field } from '../../../components/Field.tsx'
import { Input } from '../../../components/Input.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { Switch } from '../../../components/Switch.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { apiDelete, apiGet, apiPatch, apiPost } from '../../../lib/api-client.ts'
import { useAuth } from '../../../lib/auth-context.tsx'
import {
  bi,
  formatApiError,
  SettingsLoadError,
  SettingsTableLoading,
  useXmailPageMeta,
  type WorkspacePageProps,
} from './shared.tsx'

interface WebmailIdentityItem {
  readonly id: string
  readonly mailbox: string
  readonly displayName: string
  readonly email: string
  readonly replyTo: string
  readonly textSignature: string
  readonly htmlSignature: string
  readonly isDefault: boolean
  readonly createdAt: string
}

interface IdentitiesResponse {
  readonly identities: readonly WebmailIdentityItem[]
}

const EMAIL_RE = /^[^\s@/\\]+@[^\s@/\\]+$/

export function IdentitiesPage(props: WorkspacePageProps) {
  const { locale, t, pageTitle, breadcrumbs } = useXmailPageMeta(props)
  const { mailbox } = useAuth()
  const { pushToast } = useToast()

  const [loading, setLoading] = useState(true)
  const [loadError, setLoadError] = useState<{ message: string; unknownOutcome: boolean } | null>(null)
  const [identities, setIdentities] = useState<readonly WebmailIdentityItem[]>([])

  const [editorOpen, setEditorOpen] = useState(false)
  const [editing, setEditing] = useState<WebmailIdentityItem | null>(null)
  const [displayName, setDisplayName] = useState('')
  const [replyTo, setReplyTo] = useState('')
  const [textSignature, setTextSignature] = useState('')
  const [htmlSignature, setHtmlSignature] = useState('')
  const [isDefault, setIsDefault] = useState(false)
  const [saving, setSaving] = useState(false)
  const [formError, setFormError] = useState<{ message: string; unknownOutcome: boolean } | null>(null)

  const [deleteTarget, setDeleteTarget] = useState<WebmailIdentityItem | null>(null)

  const loadIdentities = useCallback(async () => {
    setLoading(true)
    setLoadError(null)
    try {
      const res = await apiGet<IdentitiesResponse>('/api/webmail/identities')
      setIdentities(res.identities)
    } catch (err) {
      setLoadError(formatApiError(err, locale))
    } finally {
      setLoading(false)
    }
  }, [locale])

  useEffect(() => {
    void loadIdentities()
  }, [loadIdentities])

  const mailboxAddress = identities[0]?.mailbox ?? mailbox ?? ''

  const openCreate = () => {
    setEditing(null)
    setDisplayName('')
    setReplyTo(mailboxAddress)
    setTextSignature('')
    setHtmlSignature('')
    setIsDefault(identities.length === 0)
    setFormError(null)
    setEditorOpen(true)
  }

  const openEdit = (item: WebmailIdentityItem) => {
    setEditing(item)
    setDisplayName(item.displayName)
    setReplyTo(item.replyTo)
    setTextSignature(item.textSignature)
    setHtmlSignature(item.htmlSignature)
    setIsDefault(item.isDefault)
    setFormError(null)
    setEditorOpen(true)
  }

  const handleSave = async (e: FormEvent) => {
    e.preventDefault()
    if (saving) return
    const trimmedName = displayName.trim()
    const trimmedReplyTo = replyTo.trim().toLowerCase()
    if (!trimmedName) {
      setFormError({ message: bi(locale, 'Display name is required.', 'الاسم المعروض مطلوب.'), unknownOutcome: false })
      return
    }
    if (!EMAIL_RE.test(trimmedReplyTo)) {
      setFormError({ message: bi(locale, 'Reply-To must be a valid email address.', 'يجب أن يكون عنوان الرد بريدًا إلكترونيًا صالحًا.'), unknownOutcome: false })
      return
    }

    setSaving(true)
    setFormError(null)
    try {
      if (editing) {
        await apiPatch(`/api/webmail/identities/${encodeURIComponent(editing.id)}`, {
          displayName: trimmedName,
          replyTo: trimmedReplyTo,
          textSignature,
          htmlSignature,
          isDefault,
        })
        pushToast({ title: bi(locale, 'Identity updated', 'تم تحديث الهوية'), tone: 'ok' })
      } else {
        await apiPost('/api/webmail/identities', {
          displayName: trimmedName,
          email: mailboxAddress,
          replyTo: trimmedReplyTo,
          textSignature,
          htmlSignature,
          isDefault,
        })
        pushToast({ title: bi(locale, 'Identity created', 'تم إنشاء الهوية'), tone: 'ok' })
      }
      setEditorOpen(false)
      await loadIdentities()
    } catch (err) {
      setFormError(formatApiError(err, locale))
    } finally {
      setSaving(false)
    }
  }

  const handleSetDefault = useCallback(async (item: WebmailIdentityItem) => {
    try {
      await apiPatch(`/api/webmail/identities/${encodeURIComponent(item.id)}`, { isDefault: true })
      pushToast({ title: bi(locale, 'Default identity updated', 'تم تحديث الهوية الافتراضية'), tone: 'ok' })
      await loadIdentities()
    } catch (err) {
      pushToast({ title: formatApiError(err, locale).message, tone: 'bad' })
    }
  }, [locale, pushToast, loadIdentities])

  const columns = useMemo<DataTableColumn<WebmailIdentityItem>[]>(() => [
    {
      id: 'displayName',
      header: bi(locale, 'Identity', 'الهوية'),
      mobileRole: 'primary',
      sortValue: row => row.displayName,
      cell: row => (
        <div className="flex flex-wrap items-center gap-2">
          <span className="font-medium text-text">{row.displayName}</span>
          {row.isDefault && <StatusBadge tone="ok" label={bi(locale, 'Default', 'افتراضي')} />}
        </div>
      ),
    },
    {
      id: 'addresses',
      header: bi(locale, 'From & reply-to', 'المرسل وعنوان الرد'),
      mobileRole: 'secondary',
      cell: row => (
        <div className="space-y-0.5 text-[13px] leading-[20px]">
          <div><Bdi className="font-mono text-text">{row.email}</Bdi></div>
          {row.replyTo !== row.email && (
            <div className="text-muted">
              {bi(locale, 'Reply-To:', 'الرد إلى:')} <Bdi className="font-mono">{row.replyTo}</Bdi>
            </div>
          )}
        </div>
      ),
    },
    {
      id: 'signature',
      header: bi(locale, 'Signature', 'التوقيع'),
      cell: row => (
        <span className="text-[13px] leading-[20px] text-text-2 line-clamp-1">
          {row.textSignature.trim() || (row.htmlSignature.trim() ? bi(locale, 'HTML signature', 'توقيع HTML') : '—')}
        </span>
      ),
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: row => (
        <div className="inline-flex items-center justify-end gap-1">
          {!row.isDefault && (
            <Button
              variant="ghost"
              size="sm"
              leadingIcon={<Check className="size-3.5" />}
              onClick={() => {
                void handleSetDefault(row)
              }}
            >
              {bi(locale, 'Set default', 'تعيين كافتراضي')}
            </Button>
          )}
          <Button
            variant="ghost"
            size="sm"
            iconOnly
            aria-label={`${t('common.edit')} ${row.displayName}`}
            onClick={() => openEdit(row)}
          >
            <Pencil className="size-4" aria-hidden="true" />
          </Button>
          <Button
            variant="ghost"
            size="sm"
            iconOnly
            aria-label={`${t('common.delete')} ${row.displayName}`}
            onClick={() => setDeleteTarget(row)}
          >
            <Trash2 className="size-4 text-bad" aria-hidden="true" />
          </Button>
        </div>
      ),
    },
  ], [locale, t, handleSetDefault])

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        primaryAction={{
          label: bi(locale, 'Add identity', 'إضافة هوية'),
          icon: <Plus className="size-4" />,
          disabled: loading || Boolean(loadError) || !mailboxAddress,
          onClick: openCreate,
        }}
      />

      {loading ? (
        <SettingsTableLoading rows={4} columns={4} />
      ) : loadError ? (
        <SettingsLoadError error={loadError} onRetry={() => { void loadIdentities() }} />
      ) : (
        <DataTable
          rows={identities}
          columns={columns}
          getRowId={row => row.id}
          getRowLabel={row => row.displayName}
          searchable={identities.length > 5}
          searchMatcher={(row, q) =>
            row.displayName.toLowerCase().includes(q)
            || row.email.toLowerCase().includes(q)
            || row.replyTo.toLowerCase().includes(q)
          }
          emptyTitle={bi(locale, 'No sender identities yet', 'لا توجد هويات إرسال بعد')}
          emptyDescription={bi(
            locale,
            'Create an identity to customize your display name, reply-to address, and email signature.',
            'أنشئ هوية لتخصيص اسم العرض وعنوان الرد وتوقيع الرسائل.',
          )}
          emptyAction={
            mailboxAddress ? (
              <Button variant="primary" size="sm" leadingIcon={<Plus className="size-4" />} onClick={openCreate}>
                {bi(locale, 'Add identity', 'إضافة هوية')}
              </Button>
            ) : undefined
          }
        />
      )}

      <Dialog
        open={editorOpen}
        onOpenChange={(open) => {
          if (!saving) setEditorOpen(open)
        }}
        title={editing ? bi(locale, 'Edit identity', 'تعديل الهوية') : bi(locale, 'Add identity', 'إضافة هوية')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setEditorOpen(false)} disabled={saving}>
              {t('common.cancel')}
            </Button>
            <Button type="submit" form="xmail-identity-form" variant="primary" loading={saving} disabled={saving}>
              {saving ? t('common.saving') : t('common.save')}
            </Button>
          </>
        }
      >
        <form id="xmail-identity-form" className="ds-form" onSubmit={(e) => { void handleSave(e) }} noValidate>
          {formError && <ErrorState message={formError.message} unknownOutcome={formError.unknownOutcome} />}

          <Field label={bi(locale, 'Display name', 'الاسم المعروض')} required>
            {({ id }) => (
              <Input
                id={id}
                value={displayName}
                onChange={e => setDisplayName(e.target.value)}
                placeholder={bi(locale, 'Support Team', 'فريق الدعم')}
                disabled={saving}
              />
            )}
          </Field>

          <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
            <Field label={bi(locale, 'Sender address', 'عنوان المرسل')}>
              {({ id }) => (
                <Input
                  id={id}
                  value={editing?.email ?? mailboxAddress}
                  disabled
                  technicalLtr
                />
              )}
            </Field>
            <Field label={bi(locale, 'Reply-To address', 'عنوان الرد')} required>
              {({ id }) => (
                <Input
                  id={id}
                  type="email"
                  value={replyTo}
                  onChange={e => setReplyTo(e.target.value)}
                  technicalLtr
                  disabled={saving}
                />
              )}
            </Field>
          </div>

          <Field label={bi(locale, 'Plain text signature', 'التوقيع النصي')}>
            {({ id }) => (
              <textarea
                id={id}
                value={textSignature}
                onChange={e => setTextSignature(e.target.value)}
                disabled={saving}
                className="ds-input min-h-[100px]"
              />
            )}
          </Field>

          <Field label={bi(locale, 'HTML signature (optional)', 'توقيع HTML (اختياري)')}>
            {({ id }) => (
              <textarea
                id={id}
                dir="ltr"
                value={htmlSignature}
                onChange={e => setHtmlSignature(e.target.value)}
                disabled={saving}
                className="ds-input min-h-[90px] font-mono"
              />
            )}
          </Field>

          <Switch
            label={bi(locale, 'Default sender identity', 'تعيين كهوية إرسال افتراضية')}
            checked={isDefault}
            onCheckedChange={setIsDefault}
            disabled={saving || Boolean(editing?.isDefault)}
          />
        </form>
      </Dialog>

      <ConfirmDialog
        open={Boolean(deleteTarget)}
        onOpenChange={(open) => {
          if (!open) setDeleteTarget(null)
        }}
        title={bi(locale, 'Delete sender identity', 'حذف هوية الإرسال')}
        description={bi(
          locale,
          'This removes the sender profile and its signature from your mailbox.',
          'سيؤدي هذا إلى إزالة ملف المرسل وتوقيعه من صندوق بريدك.',
        )}
        targetLabel={deleteTarget ? `${deleteTarget.displayName} <${deleteTarget.email}>` : undefined}
        confirmLabel={t('common.delete')}
        destructive
        onConfirm={async () => {
          if (!deleteTarget) return
          await apiDelete(`/api/webmail/identities/${encodeURIComponent(deleteTarget.id)}`, {})
          pushToast({ title: bi(locale, 'Identity deleted', 'تم حذف الهوية'), tone: 'ok' })
          await loadIdentities()
        }}
      />
    </div>
  )
}
