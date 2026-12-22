import { Plus, Trash2 } from 'lucide-react'
import { useMemo, useState, type FormEvent } from 'react'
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
import { StatStrip, type StatItem } from '../../../components/StatStrip.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { apiGet, apiPut } from '../../../lib/api-client.ts'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { formatDateTime, formatNumber } from '../../../lib/formatters.ts'
import {
  formatApiError,
  RoutingBadge,
  SettingsLoadError,
  SettingsTableLoading,
  useXmailPageMeta,
  type MailRoutingRecordState,
  type WorkspacePageProps,
} from './shared.tsx'
import { translate } from '../../../lib/i18n.tsx'
import './messages.ts'

interface ForwardersResponse {
  readonly context: { readonly mailbox: string }
  readonly forwarding: {
    readonly id: string
    readonly destinations: readonly string[]
    readonly keepCopy: true
    readonly createdAt: string
  } | null
  readonly revision: string
  readonly limit: number
  readonly review: 'managed_elsewhere' | 'duplicate_records' | null
  readonly application: MailRoutingRecordState | null
}

interface DestinationRow {
  readonly address: string
  readonly createdAt: string
}

const EMAIL_RE = /^[^\s@]+@[^\s@]+\.[^\s@]+$/

export function ForwardersPage(props: WorkspacePageProps) {
  const { locale, t, pageTitle, breadcrumbs } = useXmailPageMeta(props)
  const { pushToast } = useToast()

  const { data: view, loading, error, reload: loadForwarders } = useLiveResource((signal) =>
    apiGet<ForwardersResponse>('/api/webmail/forwarders', { signal }),
  )
  const loadError = error ? formatApiError(error, locale) : null

  const [addOpen, setAddOpen] = useState(false)
  const [newAddress, setNewAddress] = useState('')
  const [addError, setAddError] = useState<{ message: string; unknownOutcome: boolean } | null>(null)
  const [saving, setSaving] = useState(false)
  const [removeTarget, setRemoveTarget] = useState<string | null>(null)

  const destinations = useMemo<DestinationRow[]>(() => {
    const list = view?.forwarding?.destinations ?? []
    const createdAt = view?.forwarding?.createdAt ?? ''
    return list.map(address => ({ address, createdAt }))
  }, [view])

  const canEdit = view !== null && view.review === null

  const saveDestinations = async (nextDestinations: readonly string[], toastMessage: string) => {
    if (!view) return
    await apiPut<ForwardersResponse>('/api/webmail/forwarders', {
      destinations: nextDestinations,
      keepCopy: true,
      expectedRevision: view.revision,
    })
    await loadForwarders()
    pushToast({ title: toastMessage, tone: 'ok' })
  }

  const handleAdd = async (e: FormEvent) => {
    e.preventDefault()
    if (saving || !view || !canEdit) return
    const normalized = newAddress.trim().toLowerCase()
    if (!EMAIL_RE.test(normalized)) {
      setAddError({ message: translate(locale, 'xmailSettings.forwarders.enterValidDestinationEmailAddress'), unknownOutcome: false })
      return
    }
    if (normalized === view.context.mailbox.toLowerCase()) {
      setAddError({
        message: translate(locale, 'xmailSettings.forwarders.cannotForwardMailboxBackItself'),
        unknownOutcome: false,
      })
      return
    }
    const current = view.forwarding?.destinations ?? []
    if (current.includes(normalized)) {
      setAddError({ message: translate(locale, 'xmailSettings.forwarders.destinationAlreadyConfigured'), unknownOutcome: false })
      return
    }
    if (current.length >= view.limit) {
      setAddError({
        message: translate(locale, 'xmailSettings.forwarders.mostLimitForwardDestinationsAllowed', { limit: view.limit }),
        unknownOutcome: false,
      })
      return
    }

    setSaving(true)
    setAddError(null)
    try {
      await saveDestinations([...current, normalized], translate(locale, 'xmailSettings.forwarders.forwarderDestinationAdded'))
      setNewAddress('')
      setAddOpen(false)
    } catch (err) {
      setAddError(formatApiError(err, locale))
    } finally {
      setSaving(false)
    }
  }

  const columns = useMemo<DataTableColumn<DestinationRow>[]>(() => [
    {
      id: 'address',
      header: translate(locale, 'xmailSettings.forwarders.destinationAddress'),
      mobileRole: 'primary',
      sortValue: row => row.address,
      cell: row => <Bdi className="font-mono text-[13px] leading-[20px] font-medium text-text">{row.address}</Bdi>,
    },
    {
      id: 'createdAt',
      header: translate(locale, 'xmailSettings.forwarders.added'),
      mobileRole: 'secondary',
      cell: row => (
        <Bdi className="text-[13px] leading-[20px] text-text-2 tabular-nums">
          {formatDateTime(row.createdAt, locale)}
        </Bdi>
      ),
    },
  ], [locale])

  const rowActions = useMemo<readonly RowAction<DestinationRow>[]>(() => [
    {
      id: 'delete',
      action: row => (
        <Button
          variant="ghost"
          size="sm"
          iconOnly
          disabled={!canEdit}
          aria-label={`${t('common.delete')} ${row.address}`}
          onClick={() => setRemoveTarget(row.address)}
        >
          <Trash2 className="size-4 text-bad" aria-hidden="true" />
        </Button>
      ),
    },
  ], [t, canEdit])

  const stats = useMemo<StatItem[]>(() => {
    if (!view) return []
    const count = view.forwarding?.destinations.length ?? 0
    return [
      {
        id: 'destinations',
        label: translate(locale, 'xmailSettings.forwarders.forwardDestinations'),
        value: `${formatNumber(count, locale)} / ${formatNumber(view.limit, locale)}`,
      },
      {
        id: 'keep-copy',
        label: translate(locale, 'xmailSettings.forwarders.localMailboxCopy'),
        value: translate(locale, 'xmailSettings.forwarders.alwaysKept'),
        badge: { tone: 'ok', label: t('common.enabled') },
      },
      {
        id: 'host-sync',
        label: translate(locale, 'xmailSettings.forwarders.hostRouting'),
        value: view.application
          ? (view.application.state === 'applied' ? translate(locale, 'xmailSettings.forwarders.applied') : view.application.state === 'pending' ? t('common.pending') : t('common.failed'))
          : translate(locale, 'xmailSettings.forwarders.noActiveForwarder'),
      },
    ]
  }, [view, locale, t])

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={
          view?.application
            ? <RoutingBadge state={view.application.state} locale={locale} />
            : view?.review
              ? <StatusBadge tone="warn" label={translate(locale, 'xmailSettings.forwarders.managedAccountOwner')} />
              : undefined
        }
        primaryAction={{
          label: translate(locale, 'xmailSettings.forwarders.addForwarder'),
          icon: <Plus className="size-4" />,
          disabled: loading || Boolean(loadError) || !canEdit || destinations.length >= (view?.limit ?? 10),
          onClick: () => {
            setAddError(null)
            setNewAddress('')
            setAddOpen(true)
          },
        }}
      />

      {loading ? (
        <SettingsTableLoading rows={3} columns={3} />
      ) : loadError ? (
        <SettingsLoadError error={loadError} onRetry={() => { void loadForwarders() }} />
      ) : view ? (
        <div className="space-y-6">
          {view.review && (
            <ErrorState
              title={translate(locale, 'xmailSettings.forwarders.forwardingManagedAccountOwner')}
              message={translate(locale, 'xmailSettings.forwarders.forwardingRulesAddressCurrentlyManaged')}
            />
          )}

          <DataTable
            rows={destinations}
            columns={columns}
            rowActions={rowActions}
            getRowId={row => row.address}
            getRowLabel={row => row.address}
            searchable={destinations.length > 5}
            emptyTitle={translate(locale, 'xmailSettings.forwarders.noForwardersConfigured')}
            emptyDescription={translate(locale, 'xmailSettings.forwarders.incomingMailStaysMailboxOnly')}
            emptyAction={
              canEdit ? (
                <Button
                  variant="primary"
                  size="sm"
                  leadingIcon={<Plus className="size-4" />}
                  onClick={() => {
                    setAddError(null)
                    setNewAddress('')
                    setAddOpen(true)
                  }}
                >
                  {translate(locale, 'xmailSettings.forwarders.addForwarder')}
                </Button>
              ) : undefined
            }
          />
          <StatStrip items={stats} />
        </div>
      ) : null}

      <Dialog
        open={addOpen}
        onOpenChange={(open) => {
          if (!saving) setAddOpen(open)
        }}
        title={translate(locale, 'xmailSettings.forwarders.addForwarderDestination')}
        description={translate(locale, 'xmailSettings.forwarders.copyEveryForwardedMessageAlways')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setAddOpen(false)} disabled={saving}>
              {t('common.cancel')}
            </Button>
            <Button type="submit" form="xmail-add-forwarder-form" variant="primary" loading={saving} disabled={saving}>
              {t('common.add')}
            </Button>
          </>
        }
      >
        <Form id="xmail-add-forwarder-form" className="ds-form" onSubmit={(e) => { void handleAdd(e) }}>
          {addError && <ErrorState message={addError.message} unknownOutcome={addError.unknownOutcome} />}
          <Field label={translate(locale, 'xmailSettings.forwarders.destinationEmailAddress')} required>
            {({ id, invalid }) => (
              <Input
                id={id}
                type="email"
                value={newAddress}
                onChange={e => setNewAddress(e.target.value)}
                aria-invalid={invalid || undefined}
                placeholder="colleague@example.com"
                technicalLtr
                disabled={saving}
                autoFocus
              />
            )}
          </Field>
        </Form>
      </Dialog>

      <ConfirmDialog
        reversible
        open={Boolean(removeTarget)}
        onOpenChange={(open) => {
          if (!open) setRemoveTarget(null)
        }}
        title={translate(locale, 'xmailSettings.forwarders.removeForwarderDestination')}
        description={translate(locale, 'xmailSettings.forwarders.newMailNoLongerForwarded')}
        targetLabel={removeTarget ?? ''}
        confirmLabel={t('common.delete')}
        destructive
        onConfirm={async () => {
          if (!removeTarget || !view) return
          const next = (view.forwarding?.destinations ?? []).filter(addr => addr !== removeTarget)
          await saveDestinations(next, translate(locale, 'xmailSettings.forwarders.forwarderDestinationRemoved'))
        }}
      />
    </div>
  )
}
