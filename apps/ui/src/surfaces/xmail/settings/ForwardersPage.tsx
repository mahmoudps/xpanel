import { Plus, Trash2 } from 'lucide-react'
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
import { StatStrip, type StatItem } from '../../../components/StatStrip.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { apiGet, apiPut } from '../../../lib/api-client.ts'
import { formatDateTime, formatNumber } from '../../../lib/formatters.ts'
import {
  bi,
  formatApiError,
  RoutingBadge,
  SettingsLoadError,
  SettingsTableLoading,
  useXmailPageMeta,
  type MailRoutingRecordState,
  type WorkspacePageProps,
} from './shared.tsx'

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

  const [loading, setLoading] = useState(true)
  const [loadError, setLoadError] = useState<{ message: string; unknownOutcome: boolean } | null>(null)
  const [view, setView] = useState<ForwardersResponse | null>(null)

  const [addOpen, setAddOpen] = useState(false)
  const [newAddress, setNewAddress] = useState('')
  const [addError, setAddError] = useState<{ message: string; unknownOutcome: boolean } | null>(null)
  const [saving, setSaving] = useState(false)
  const [removeTarget, setRemoveTarget] = useState<string | null>(null)

  const loadForwarders = useCallback(async () => {
    setLoading(true)
    setLoadError(null)
    try {
      const res = await apiGet<ForwardersResponse>('/api/webmail/forwarders')
      setView(res)
    } catch (err) {
      setLoadError(formatApiError(err, locale))
    } finally {
      setLoading(false)
    }
  }, [locale])

  useEffect(() => {
    void loadForwarders()
  }, [loadForwarders])

  const destinations = useMemo<DestinationRow[]>(() => {
    const list = view?.forwarding?.destinations ?? []
    const createdAt = view?.forwarding?.createdAt ?? ''
    return list.map(address => ({ address, createdAt }))
  }, [view])

  const canEdit = view !== null && view.review === null

  const saveDestinations = async (nextDestinations: readonly string[], toastMessage: string) => {
    if (!view) return
    const updated = await apiPut<ForwardersResponse>('/api/webmail/forwarders', {
      destinations: nextDestinations,
      keepCopy: true,
      expectedRevision: view.revision,
    })
    setView(updated)
    pushToast({ title: toastMessage, tone: 'ok' })
  }

  const handleAdd = async (e: FormEvent) => {
    e.preventDefault()
    if (saving || !view || !canEdit) return
    const normalized = newAddress.trim().toLowerCase()
    if (!EMAIL_RE.test(normalized)) {
      setAddError({ message: bi(locale, 'Enter a valid destination email address.', 'أدخل عنوان بريد إلكتروني صالحًا.'), unknownOutcome: false })
      return
    }
    if (normalized === view.context.mailbox.toLowerCase()) {
      setAddError({
        message: bi(locale, 'Cannot forward a mailbox back to itself.', 'لا يمكن إعادة توجيه صندوق البريد إلى نفسه.'),
        unknownOutcome: false,
      })
      return
    }
    const current = view.forwarding?.destinations ?? []
    if (current.includes(normalized)) {
      setAddError({ message: bi(locale, 'This destination is already configured.', 'هذا العنوان مضاف بالفعل.'), unknownOutcome: false })
      return
    }
    if (current.length >= view.limit) {
      setAddError({
        message: bi(locale, `At most ${view.limit} forward destinations are allowed.`, `الحد الأقصى هو ${view.limit} عناوين إعادة توجيه.`),
        unknownOutcome: false,
      })
      return
    }

    setSaving(true)
    setAddError(null)
    try {
      await saveDestinations([...current, normalized], bi(locale, 'Forwarder destination added', 'تمت إضافة عنوان إعادة التوجيه'))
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
      header: bi(locale, 'Destination address', 'عنوان الوجهة'),
      mobileRole: 'primary',
      sortValue: row => row.address,
      cell: row => <Bdi className="font-mono text-[13px] leading-[20px] font-medium text-text">{row.address}</Bdi>,
    },
    {
      id: 'createdAt',
      header: bi(locale, 'Added', 'تاريخ الإضافة'),
      mobileRole: 'secondary',
      cell: row => (
        <Bdi className="text-[13px] leading-[20px] text-text-2 tabular-nums">
          {formatDateTime(row.createdAt, locale)}
        </Bdi>
      ),
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: row => (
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
  ], [locale, t, canEdit])

  const stats = useMemo<StatItem[]>(() => {
    if (!view) return []
    const count = view.forwarding?.destinations.length ?? 0
    return [
      {
        id: 'destinations',
        label: bi(locale, 'Forward destinations', 'وجهات إعادة التوجيه'),
        value: `${formatNumber(count, locale)} / ${formatNumber(view.limit, locale)}`,
      },
      {
        id: 'keep-copy',
        label: bi(locale, 'Local mailbox copy', 'النسخة المحلية'),
        value: bi(locale, 'Always kept', 'محفوظة دائمًا'),
        badge: { tone: 'ok', label: t('common.enabled') },
      },
      {
        id: 'host-sync',
        label: bi(locale, 'Host routing', 'توجيه الخادم'),
        value: view.application
          ? (view.application.state === 'applied' ? bi(locale, 'Applied', 'مطبّق') : view.application.state === 'pending' ? t('common.pending') : t('common.failed'))
          : bi(locale, 'No active forwarder', 'لا يوجد توجيه نشط'),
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
              ? <StatusBadge tone="warn" label={bi(locale, 'Managed by account owner', 'مُدار بواسطة مالك الحساب')} />
              : undefined
        }
        primaryAction={{
          label: bi(locale, 'Add forwarder', 'إضافة إعادة توجيه'),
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
          <StatStrip items={stats} />

          {view.review && (
            <ErrorState
              title={bi(locale, 'Forwarding managed by account owner', 'إعادة التوجيه مُدارة بواسطة مالك الحساب')}
              message={bi(
                locale,
                'Forwarding rules for this address are currently managed at the account level or contain duplicate records.',
                'قواعد إعادة التوجيه لهذا العنوان مُدارة حاليًا على مستوى الحساب أو تحتوي على سجلات مكررة.',
              )}
            />
          )}

          <DataTable
            rows={destinations}
            columns={columns}
            getRowId={row => row.address}
            getRowLabel={row => row.address}
            searchable={destinations.length > 5}
            emptyTitle={bi(locale, 'No forwarders configured', 'لا توجد قواعد إعادة توجيه')}
            emptyDescription={bi(
              locale,
              'Incoming mail stays in this mailbox only. Add a destination to also forward copies.',
              'يبقى البريد الوارد في هذا الصندوق فقط. أضف عنوان وجهة لإرسال نسخ إليه أيضًا.',
            )}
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
                  {bi(locale, 'Add forwarder', 'إضافة إعادة توجيه')}
                </Button>
              ) : undefined
            }
          />
        </div>
      ) : null}

      <Dialog
        open={addOpen}
        onOpenChange={(open) => {
          if (!saving) setAddOpen(open)
        }}
        title={bi(locale, 'Add forwarder destination', 'إضافة وجهة إعادة توجيه')}
        description={bi(
          locale,
          'A copy of every forwarded message always remains in your mailbox.',
          'تبقى نسخة من كل رسالة معاد توجيهها في صندوق بريدك دائمًا.',
        )}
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
        <form id="xmail-add-forwarder-form" className="ds-form" onSubmit={(e) => { void handleAdd(e) }} noValidate>
          {addError && <ErrorState message={addError.message} unknownOutcome={addError.unknownOutcome} />}
          <Field label={bi(locale, 'Destination email address', 'عنوان البريد الوجهة')} required>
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
        </form>
      </Dialog>

      <ConfirmDialog
        open={Boolean(removeTarget)}
        onOpenChange={(open) => {
          if (!open) setRemoveTarget(null)
        }}
        title={bi(locale, 'Remove forwarder destination', 'إزالة وجهة إعادة التوجيه')}
        description={bi(
          locale,
          'Incoming mail will no longer be forwarded to this address.',
          'لن يُعاد توجيه البريد الوارد إلى هذا العنوان بعد الآن.',
        )}
        targetLabel={removeTarget ?? undefined}
        confirmLabel={t('common.delete')}
        destructive
        onConfirm={async () => {
          if (!removeTarget || !view) return
          const next = (view.forwarding?.destinations ?? []).filter(addr => addr !== removeTarget)
          await saveDestinations(next, bi(locale, 'Forwarder destination removed', 'تمت إزالة وجهة إعادة التوجيه'))
        }}
      />
    </div>
  )
}
