import { Check, Pencil, Plus, Trash2 } from 'lucide-react'
import { useCallback, useMemo, useState, type FormEvent } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Form } from '../../../components/Form.tsx'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { DataTable, type DataTableColumn, type RowAction } from '../../../components/DataTable.tsx'
import { Dialog } from '../../../components/Dialog.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Field } from '../../../components/Field.tsx'
import { Input } from '../../../components/Input.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { Switch } from '../../../components/Switch.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { apiDelete, apiGet, apiPatch, apiPost } from '../../../lib/api-client.ts'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { useAuth } from '../../../lib/auth-context.tsx'
import {
  formatApiError,
  SettingsLoadError,
  SettingsTableLoading,
  useXmailPageMeta,
  type WorkspacePageProps,
} from './shared.tsx'
import { translate } from '../../../lib/i18n.tsx'
import './messages.ts'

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

  const { data, loading, error, reload: loadIdentities } = useLiveResource(async (signal) => {
    const res = await apiGet<IdentitiesResponse>('/api/webmail/identities', { signal })
    return res.identities
  })
  const identities = data ?? []
  const loadError = error ? formatApiError(error, locale) : null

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
      setFormError({ message: translate(locale, 'xmailSettings.identities.displayNameRequired'), unknownOutcome: false })
      return
    }
    if (!EMAIL_RE.test(trimmedReplyTo)) {
      setFormError({ message: translate(locale, 'xmailSettings.identities.replytoMustValidEmailAddress'), unknownOutcome: false })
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
        pushToast({ title: translate(locale, 'xmailSettings.identities.identityUpdated'), tone: 'ok' })
      } else {
        await apiPost('/api/webmail/identities', {
          displayName: trimmedName,
          email: mailboxAddress,
          replyTo: trimmedReplyTo,
          textSignature,
          htmlSignature,
          isDefault,
        })
        pushToast({ title: translate(locale, 'xmailSettings.identities.identityCreated'), tone: 'ok' })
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
      pushToast({ title: translate(locale, 'xmailSettings.identities.defaultIdentityUpdated'), tone: 'ok' })
      await loadIdentities()
    } catch (err) {
      pushToast({ title: formatApiError(err, locale).message, tone: 'bad' })
    }
  }, [locale, pushToast, loadIdentities])

  const columns = useMemo<DataTableColumn<WebmailIdentityItem>[]>(() => [
    {
      id: 'displayName',
      header: translate(locale, 'xmailSettings.identities.identity'),
      mobileRole: 'primary',
      sortValue: row => row.displayName,
      cell: row => (
        <div className="flex flex-wrap items-center gap-2">
          <span className="font-medium text-text">{row.displayName}</span>
          {row.isDefault && <StatusBadge tone="ok" label={translate(locale, 'xmailSettings.identities.default')} />}
        </div>
      ),
    },
    {
      id: 'addresses',
      header: translate(locale, 'xmailSettings.identities.replyto'),
      mobileRole: 'secondary',
      cell: row => (
        <div className="space-y-0.5 text-[13px] leading-[20px]">
          <div><Bdi className="font-mono text-text">{row.email}</Bdi></div>
          {row.replyTo !== row.email && (
            <div className="text-muted">
              {translate(locale, 'xmailSettings.identities.replytoDiv')} <Bdi className="font-mono">{row.replyTo}</Bdi>
            </div>
          )}
        </div>
      ),
    },
    {
      id: 'signature',
      header: translate(locale, 'xmailSettings.identities.signature'),
      cell: row => (
        <span className="text-[13px] leading-[20px] text-text-2 line-clamp-1">
          {row.textSignature.trim() || (row.htmlSignature.trim() ? translate(locale, 'xmailSettings.identities.htmlSignature') : '—')}
        </span>
      ),
    },
  ], [locale])

  const rowActions = useMemo<readonly RowAction<WebmailIdentityItem>[]>(() => [
    {
      id: 'default',
      action: row => !row.isDefault && (
        <Button
          variant="ghost"
          size="sm"
          leadingIcon={<Check className="size-3.5" />}
          onClick={() => {
            void handleSetDefault(row)
          }}
        >
          {translate(locale, 'xmailSettings.identities.setDefault')}
        </Button>
      ),
    },
    {
      id: 'edit',
      action: row => (
        <Button
          variant="ghost"
          size="sm"
          iconOnly
          aria-label={`${t('common.edit')} ${row.displayName}`}
          onClick={() => openEdit(row)}
        >
          <Pencil className="size-4" aria-hidden="true" />
        </Button>
      ),
    },
    {
      id: 'delete',
      action: row => (
        <Button
          variant="ghost"
          size="sm"
          iconOnly
          aria-label={`${t('common.delete')} ${row.displayName}`}
          onClick={() => setDeleteTarget(row)}
        >
          <Trash2 className="size-4 text-bad" aria-hidden="true" />
        </Button>
      ),
    },
  ], [locale, t, handleSetDefault])

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        primaryAction={{
          label: translate(locale, 'xmailSettings.identities.addIdentity'),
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
          rowActions={rowActions}
          getRowId={row => row.id}
          getRowLabel={row => row.displayName}
          searchable={identities.length > 5}
          searchMatcher={(row, q) =>
            row.displayName.toLowerCase().includes(q)
            || row.email.toLowerCase().includes(q)
            || row.replyTo.toLowerCase().includes(q)
          }
          emptyTitle={translate(locale, 'xmailSettings.identities.noSenderIdentitiesYet')}
          emptyDescription={translate(locale, 'xmailSettings.identities.createIdentityCustomizeDisplayName')}
          emptyAction={
            mailboxAddress ? (
              <Button variant="primary" size="sm" leadingIcon={<Plus className="size-4" />} onClick={openCreate}>
                {translate(locale, 'xmailSettings.identities.addIdentity')}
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
        title={editing ? translate(locale, 'xmailSettings.identities.editIdentity') : translate(locale, 'xmailSettings.identities.addIdentity')}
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
        <Form id="xmail-identity-form" className="ds-form" onSubmit={(e) => { void handleSave(e) }}>
          {formError && <ErrorState message={formError.message} unknownOutcome={formError.unknownOutcome} />}

          <Field label={translate(locale, 'xmailSettings.identities.displayName')} required>
            {({ id }) => (
              <Input
                id={id}
                value={displayName}
                onChange={e => setDisplayName(e.target.value)}
                placeholder={translate(locale, 'xmailSettings.identities.supportTeam')}
                disabled={saving}
              />
            )}
          </Field>

          <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
            <Field label={translate(locale, 'xmailSettings.identities.senderAddress')}>
              {({ id }) => (
                <Input
                  id={id}
                  value={editing?.email ?? mailboxAddress}
                  disabled
                  technicalLtr
                />
              )}
            </Field>
            <Field label={translate(locale, 'xmailSettings.identities.replytoAddress')} required>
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

          <Field label={translate(locale, 'xmailSettings.identities.plainTextSignature')}>
            {({ id }) => (
              <textarea
                id={id}
                value={textSignature}
                onChange={e => setTextSignature(e.target.value)}
                disabled={saving}
                rows={4}
                className="ds-input"
              />
            )}
          </Field>

          <Field label={translate(locale, 'xmailSettings.identities.htmlSignatureOptional')}>
            {({ id }) => (
              <textarea
                id={id}
                dir="ltr"
                value={htmlSignature}
                onChange={e => setHtmlSignature(e.target.value)}
                disabled={saving}
                rows={4}
                className="ds-input font-mono"
              />
            )}
          </Field>

          <Switch
            label={translate(locale, 'xmailSettings.identities.defaultSenderIdentity')}
            checked={isDefault}
            onCheckedChange={setIsDefault}
            disabled={saving || Boolean(editing?.isDefault)}
          />
        </Form>
      </Dialog>

      <ConfirmDialog
        reversible={false}
        open={Boolean(deleteTarget)}
        onOpenChange={(open) => {
          if (!open) setDeleteTarget(null)
        }}
        title={translate(locale, 'xmailSettings.identities.deleteSenderIdentity')}
        description={translate(locale, 'xmailSettings.identities.senderProfileSignatureDeletedCannot')}
        targetLabel={deleteTarget ? `${deleteTarget.displayName} <${deleteTarget.email}>` : ''}
        confirmLabel={t('common.delete')}
        destructive
        onConfirm={async () => {
          if (!deleteTarget) return
          await apiDelete(`/api/webmail/identities/${encodeURIComponent(deleteTarget.id)}`, {})
          pushToast({ title: translate(locale, 'xmailSettings.identities.identityDeleted'), tone: 'ok' })
          await loadIdentities()
        }}
      />
    </div>
  )
}
